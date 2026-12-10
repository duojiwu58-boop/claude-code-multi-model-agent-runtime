$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required' }
$project = Split-Path -Parent $PSScriptRoot
$install = 'C:\Program Files\ClaudeCodeBridge'
$backup = Join-Path $env:LOCALAPPDATA ('ClaudeCodeBridge\backups\gemini-neon-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss'))
$service = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($service.PathName -ne ('"' + $install + '\claude-bridge.exe" --windows-service')) { throw 'Unexpected service path' }
$headers = @{Authorization='Bearer ' + [IO.File]::ReadAllText((Join-Path $install 'local-auth-token')).Trim()}
function Get-BridgeStatus { Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -NoProxy -TimeoutSec 5 }
$before = Get-BridgeStatus
if ($before.status -ne 'ok') { throw 'Bridge unhealthy before deployment' }
if (Get-Process -Name ClaudeBridgeManager -ErrorAction SilentlyContinue) { throw 'GUI started during preparation; close it before deployment' }
$files = @(
    @{source=(Join-Path $project 'target\x86_64-pc-windows-msvc\release\claude-bridge.exe'); name='claude-bridge.exe'},
    @{source=(Join-Path $project 'ClaudeBridgeManager.exe'); name='ClaudeBridgeManager.exe'}
)
foreach ($file in $files) {
    if (!(Test-Path -LiteralPath $file.source -PathType Leaf)) { throw 'Missing build artifact' }
    $file.target = (Resolve-Path -LiteralPath (Join-Path $install $file.name)).Path
    if ([IO.Path]::GetDirectoryName($file.target) -ne $install) { throw 'Unexpected deployment target' }
}
$null = New-Item -ItemType Directory -Path $backup
foreach ($file in $files) {
    Copy-Item -LiteralPath $file.target -Destination (Join-Path $backup $file.name)
    if ((Get-FileHash -LiteralPath $file.target).Hash -ne (Get-FileHash -LiteralPath (Join-Path $backup $file.name)).Hash) { throw 'Backup mismatch' }
}
$record = @{state='backed_up'; backup=$backup; original_profile=$before.active_profile.file; original_thinking=$before.gemini_thinking_level}
$recordPath=Join-Path $backup 'deployment.json'
$record | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $recordPath -Encoding utf8
try {
    Stop-Service -Name ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    foreach ($file in $files) {
        Copy-Item -LiteralPath $file.source -Destination $file.target
        if ((Get-FileHash -LiteralPath $file.source).Hash -ne (Get-FileHash -LiteralPath $file.target).Hash) { throw 'Installed hash mismatch' }
    }
    Start-Service -Name ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $after=$null
    for ($i=0; $i -lt 20; $i++) {
        try { $after=Get-BridgeStatus; break } catch { Start-Sleep -Milliseconds 300 }
    }
    if ($after.status -ne 'ok' -or $after.active_profile.file -ne $before.active_profile.file) { throw 'Installed health/routing verification failed' }
    $record.state='deployed'
    $record.files=@($files | ForEach-Object { @{path=$_.target;sha256=(Get-FileHash -LiteralPath $_.target).Hash} })
    $record.pid=(Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'").ProcessId
    $record | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $recordPath -Encoding utf8
    $record | ConvertTo-Json -Depth 6
} catch {
    $failure=$_.Exception.Message
    Stop-Service -Name ClaudeCodeBridge -ErrorAction SilentlyContinue
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    foreach ($file in $files) {
        Copy-Item -LiteralPath (Join-Path $backup $file.name) -Destination $file.target
        if ((Get-FileHash -LiteralPath (Join-Path $backup $file.name)).Hash -ne (Get-FileHash -LiteralPath $file.target).Hash) { throw "Rollback hash mismatch after: $failure" }
    }
    Start-Service -Name ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $record.state='rolled_back'; $record.error=$failure
    $record | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $recordPath -Encoding utf8
    throw "Deployment rolled back: $failure"
}
