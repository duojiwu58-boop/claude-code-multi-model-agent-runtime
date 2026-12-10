$ErrorActionPreference = 'Stop'
$projectDir = 'D:\dev\apps\codex-gemini-bridge'
$source = (Resolve-Path -LiteralPath (Join-Path $projectDir 'target\x86_64-pc-windows-msvc\release\claude-bridge.exe')).Path
$destination = (Resolve-Path -LiteralPath 'C:\Program Files\ClaudeCodeBridge\claude-bridge.exe').Path
if ($destination -ne 'C:\Program Files\ClaudeCodeBridge\claude-bridge.exe') { throw 'Unexpected destination' }
$serviceInfo = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($serviceInfo.PathName -ne ('"' + $destination + '" --windows-service')) { throw 'Service binary mismatch' }
$backup = Join-Path $PSScriptRoot 'claude-bridge.previous.exe'
if (Test-Path -LiteralPath $backup) { throw 'Backup already exists; inspect previous deployment before retrying' }
$previousHash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
$releaseHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
Copy-Item -LiteralPath $destination -Destination $backup
if ((Get-FileHash -LiteralPath $backup -Algorithm SHA256).Hash -ne $previousHash) { throw 'Backup hash mismatch' }
$manifest = @{created=(Get-Date).ToString('o'); source=$source; destination=$destination; backup=$backup; previous_sha256=$previousHash; release_sha256=$releaseHash; state='backed_up'}
$manifest | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'deployment.json') -Encoding utf8
$headers = @{Authorization=('Bearer ' + (Get-Content -LiteralPath (Join-Path $projectDir 'service\local-auth-token') -Raw).Trim())}
try {
    Stop-Service -Name 'ClaudeCodeBridge' -ErrorAction Stop
    (Get-Service -Name 'ClaudeCodeBridge').WaitForStatus([ServiceProcess.ServiceControllerStatus]::Stopped, [TimeSpan]::FromSeconds(30))
    Copy-Item -LiteralPath $source -Destination $destination
    if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ne $releaseHash) { throw 'Deployed hash mismatch' }
    Start-Service -Name 'ClaudeCodeBridge' -ErrorAction Stop
    (Get-Service -Name 'ClaudeCodeBridge').WaitForStatus([ServiceProcess.ServiceControllerStatus]::Running, [TimeSpan]::FromSeconds(30))
    $status = $null
    for ($attempt=0; $attempt -lt 20; $attempt++) {
        try { $status=Invoke-RestMethod -Uri 'http://127.0.0.1:18787/admin/status' -Headers $headers -TimeoutSec 2; break }
        catch { Start-Sleep -Milliseconds 300 }
    }
    if ($null -eq $status -or $status.status -ne 'ok') { throw 'Updated service failed health check' }
    if ($status.active_profile.transport -ne 'codex' -or $status.active_profile.model -ne 'gpt-6.1-sol') { throw 'Active provider changed unexpectedly' }
    if ($null -eq $status.codex_continuity) { throw 'Updated continuity diagnostics missing' }
    if ($status.codex_capabilities.http_apis -notcontains 'responses' -or $status.codex_capabilities.tool_images -ne 'native_thread_supplemental_media') { throw 'Codex API fix capabilities are missing' }
    $status | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'status-after-deploy.json') -Encoding utf8
    $manifest.state='deployed'
    $manifest.completed=(Get-Date).ToString('o')
    $manifest.process_id=(Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'").ProcessId
    $manifest | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'deployment.json') -Encoding utf8
    Write-Output ($manifest | ConvertTo-Json -Compress)
}
catch {
    $failure=$_.Exception.Message
    Stop-Service -Name 'ClaudeCodeBridge' -ErrorAction SilentlyContinue
    (Get-Service -Name 'ClaudeCodeBridge').WaitForStatus([ServiceProcess.ServiceControllerStatus]::Stopped, [TimeSpan]::FromSeconds(30))
    Copy-Item -LiteralPath $backup -Destination $destination
    Start-Service -Name 'ClaudeCodeBridge'
    $manifest.state='rolled_back'
    $manifest.error=$failure
    $manifest | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'deployment.json') -Encoding utf8
    throw "Deployment failed and backup restored: $failure"
}
