$ErrorActionPreference = 'Stop'
$project = 'D:\dev\apps\codex-gemini-bridge'
$install = 'C:\Program Files\ClaudeCodeBridge'
$profilePath = 'C:\Users\bobwu\.claude\bridge-providers\gemini-4.json'
$settingsPath = 'C:\Users\bobwu\.claude\settings.json'
$backup = Join-Path 'C:\Users\bobwu\.claude\bridge-backups' ('argon-long-decode-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$service = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($service.PathName -ne ('"' + $install + '\claude-bridge.exe" --windows-service')) { throw 'Unexpected service executable' }
$headers = @{Authorization=('Bearer ' + (Get-Content -LiteralPath (Join-Path $install 'local-auth-token') -Raw).Trim())}
$before = Invoke-RestMethod -Uri 'http://127.0.0.1:18787/admin/status' -Headers $headers -TimeoutSec 5
if ($before.active_profile.file -ne 'gemini-4.json' -or $before.active_profile.model -ne 'gemini-4-argon') { throw 'Active profile changed; reassess before deploying' }
if (Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq (Join-Path $install 'ClaudeBridgeManager.exe') }) { throw 'GUI started during preparation; close it before replacement' }
$files = @(
    @{source=(Join-Path $project 'target\x86_64-pc-windows-msvc\release\claude-bridge.exe'); destination=(Join-Path $install 'claude-bridge.exe')},
    @{source=(Join-Path $project 'ClaudeBridgeManager.exe'); destination=(Join-Path $install 'ClaudeBridgeManager.exe')},
    @{source=(Join-Path $project 'PROVIDER_CONFIG.md'); destination=(Join-Path $install 'PROVIDER_CONFIG.md')}
)
foreach ($file in $files) { if (!(Test-Path -LiteralPath $file.source -PathType Leaf) -or !(Test-Path -LiteralPath $file.destination -PathType Leaf)) { throw 'Deployment file missing' } }
New-Item -ItemType Directory -Path $backup | Out-Null
$targets = @($files | ForEach-Object { $_.destination }) + @($profilePath,$settingsPath)
foreach ($target in $targets) {
    $saved = Join-Path $backup ([IO.Path]::GetFileName($target))
    Copy-Item -LiteralPath $target -Destination $saved
    if ((Get-FileHash -LiteralPath $target).Hash -ne (Get-FileHash -LiteralPath $saved).Hash) { throw 'Backup verification failed' }
}

function Write-PreservedJsonText([string]$Path, [string]$Text) {
    $bytes=[IO.File]::ReadAllBytes($Path)
    $bom=$bytes.Length -ge 3 -and $bytes[0] -eq 239 -and $bytes[1] -eq 187 -and $bytes[2] -eq 191
    [IO.File]::WriteAllText($Path,$Text,[Text.UTF8Encoding]::new($bom))
}

$manifest=@{backup=$backup;started=(Get-Date).ToUniversalTime().ToString('o');state='backed_up'}
$record=Join-Path $PSScriptRoot 'deployment.json'
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $record -Encoding utf8
try {
    Stop-Service -Name ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    $profileText=[IO.File]::ReadAllText($profilePath)
    if ([regex]::Matches($profileText,'"max_output_tokens"\s*:\s*65536').Count -ne 1) { throw 'Unexpected profile output cap' }
    $profileText=[regex]::Replace($profileText,'("max_output_tokens"\s*:\s*)65536','${1}262144')
    $profileText=[regex]::Replace($profileText,'("default_reasoning_effort"\s*:\s*)"high"','${1}"medium"')
    $parsed=$profileText | ConvertFrom-Json
    if ($parsed.capabilities.max_output_tokens -ne 262144 -or !$parsed.capabilities.gemini_store) { throw 'Invalid revised profile' }
    Write-PreservedJsonText $profilePath $profileText
    $settingsText=[IO.File]::ReadAllText($settingsPath)
    if ([regex]::Matches($settingsText,'"CLAUDE_CODE_MAX_OUTPUT_TOKENS"\s*:\s*"65536"').Count -ne 1) { throw 'Unexpected Claude output cap' }
    $settingsText=[regex]::Replace($settingsText,'("CLAUDE_CODE_MAX_OUTPUT_TOKENS"\s*:\s*)"65536"','${1}"262144"')
    $null=$settingsText | ConvertFrom-Json
    Write-PreservedJsonText $settingsPath $settingsText
    foreach($file in $files) {
        Copy-Item -LiteralPath $file.source -Destination $file.destination
        if ((Get-FileHash -LiteralPath $file.source).Hash -ne (Get-FileHash -LiteralPath $file.destination).Hash) { throw 'Installed file hash mismatch' }
    }
    Start-Service ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $after=$null
    for($i=0;$i -lt 30;$i++) {
        try { $after=Invoke-RestMethod -Uri 'http://127.0.0.1:18787/admin/status' -Headers $headers -TimeoutSec 2; break }
        catch { Start-Sleep -Milliseconds 300 }
    }
    if ($after.status -ne 'ok' -or $after.active_profile.file -ne 'gemini-4.json' -or $after.active_profile.capabilities.max_output_tokens -ne 262144 -or $after.gemini_thinking_level -ne 'medium') { throw 'Updated service configuration verification failed' }
    $manifest.state='deployed'
    $manifest.completed=(Get-Date).ToUniversalTime().ToString('o')
    $manifest.process_id=(Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'").ProcessId
    $manifest.profile='gemini-4.json'
    $manifest.max_output_tokens=262144
    $manifest.thinking='medium'
    $manifest.files=@($files | ForEach-Object { @{path=$_.destination;sha256=(Get-FileHash -LiteralPath $_.destination).Hash} })
    $manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $record -Encoding utf8
    $manifest | ConvertTo-Json -Depth 6
} catch {
    $failure=$_.Exception.Message
    Stop-Service ClaudeCodeBridge -ErrorAction SilentlyContinue
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    foreach($target in $targets) { Copy-Item -LiteralPath (Join-Path $backup ([IO.Path]::GetFileName($target))) -Destination $target }
    Start-Service ClaudeCodeBridge
    $manifest.state='rolled_back'
    $manifest.error=$failure
    $manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $record -Encoding utf8
    throw "Deployment failed and restored backup: $failure"
}
