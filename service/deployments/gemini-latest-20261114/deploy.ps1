$ErrorActionPreference = 'Stop'
$project = 'D:\dev\apps\codex-gemini-bridge'
$install = 'C:\Program Files\ClaudeCodeBridge'
$serviceName = 'ClaudeCodeBridge'
$record = Join-Path $PSScriptRoot 'deployment.json'
$backup = Join-Path 'C:\Users\bobwu\.claude\bridge-backups' ('gemini-latest-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$expectedServicePath = '"' + $install + '\claude-bridge.exe" --windows-service'
$service = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($service.PathName -ne $expectedServicePath) { throw 'Service executable differs from inspected installation' }
$headers = @{Authorization='Bearer ' + (Get-Content -LiteralPath (Join-Path $install 'local-auth-token') -Raw).Trim()}
$before = Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -TimeoutSec 5
if ($before.status -ne 'ok') { throw 'Service is not healthy before deployment' }
$gui = @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq (Join-Path $install 'ClaudeBridgeManager.exe') })
if ($gui.Count -gt 0) { throw 'GUI is running; inspect and close before replacement' }
$files = @(
    @{source=(Join-Path $project 'target\x86_64-pc-windows-msvc\release\claude-bridge.exe'); destination=(Join-Path $install 'claude-bridge.exe')},
    @{source=(Join-Path $project 'ClaudeBridgeManager.exe'); destination=(Join-Path $install 'ClaudeBridgeManager.exe')},
    @{source=(Join-Path $project 'PROVIDER_CONFIG.md'); destination=(Join-Path $install 'PROVIDER_CONFIG.md')}
)
foreach ($file in $files) {
    if (!(Test-Path -LiteralPath $file.source -PathType Leaf) -or !(Test-Path -LiteralPath $file.destination -PathType Leaf)) { throw 'Missing deployment source or target' }
    $resolved = (Resolve-Path -LiteralPath $file.destination).Path
    if ([IO.Path]::GetDirectoryName($resolved) -ne $install) { throw 'Deployment target escaped installation directory' }
}
New-Item -ItemType Directory -Path $backup | Out-Null
foreach ($file in $files) {
    $saved = Join-Path $backup ([IO.Path]::GetFileName($file.destination))
    Copy-Item -LiteralPath $file.destination -Destination $saved
    if ((Get-FileHash -LiteralPath $file.destination).Hash -ne (Get-FileHash -LiteralPath $saved).Hash) { throw 'Backup hash mismatch' }
}
$manifest = @{
    state='backed_up'; backup=$backup; started=[DateTime]::UtcNow.ToString('o')
    original_pid=$service.ProcessId; active_profile=$before.active_profile.file; active_model=$before.active_profile.model
    thinking=$before.gemini_thinking_level
}
$manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $record -Encoding utf8
try {
    Stop-Service -Name $serviceName
    (Get-Service $serviceName).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    foreach ($file in $files) {
        Copy-Item -LiteralPath $file.source -Destination $file.destination
        if ((Get-FileHash -LiteralPath $file.source).Hash -ne (Get-FileHash -LiteralPath $file.destination).Hash) { throw 'Installed hash mismatch' }
    }
    Start-Service -Name $serviceName
    (Get-Service $serviceName).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $after=$null
    for ($attempt=0; $attempt -lt 30; $attempt++) {
        try { $after=Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -TimeoutSec 2; break }
        catch { Start-Sleep -Milliseconds 300 }
    }
    if ($null -eq $after -or $after.status -ne 'ok' -or $after.active_profile.file -ne $before.active_profile.file -or $after.active_profile.model -ne $before.active_profile.model -or $after.gemini_thinking_level -ne $before.gemini_thinking_level) { throw 'Installed health or preserved routing check failed' }
    if ($after.active_profile.model -eq 'gemini-4-hydrogen' -and $after.gemini_thinking_choices -notcontains 'xhigh') { throw 'Installed service is missing Hydrogen xhigh capability' }
    $manifest.state='deployed'
    $manifest.completed=[DateTime]::UtcNow.ToString('o')
    $manifest.process_id=(Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'").ProcessId
    $manifest.thinking_choices=$after.gemini_thinking_choices
    $manifest.files=@($files | ForEach-Object { @{path=$_.destination;sha256=(Get-FileHash -LiteralPath $_.destination).Hash} })
    $manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $record -Encoding utf8
    $manifest | ConvertTo-Json -Depth 8
} catch {
    $failure=$_.Exception.Message
    Stop-Service -Name $serviceName -ErrorAction SilentlyContinue
    (Get-Service $serviceName).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    foreach ($file in $files) {
        $saved=Join-Path $backup ([IO.Path]::GetFileName($file.destination))
        Copy-Item -LiteralPath $saved -Destination $file.destination
        if ((Get-FileHash -LiteralPath $saved).Hash -ne (Get-FileHash -LiteralPath $file.destination).Hash) { throw "Rollback hash mismatch after: $failure" }
    }
    Start-Service -Name $serviceName
    (Get-Service $serviceName).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $manifest.state='rolled_back'
    $manifest.error=$failure
    $manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $record -Encoding utf8
    throw "Deployment failed; original files restored and service running: $failure"
}
