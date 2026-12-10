$ErrorActionPreference = 'Stop'
$source = (Resolve-Path -LiteralPath 'D:\dev\apps\codex-gemini-bridge\target\x86_64-pc-windows-msvc\release\claude-bridge.exe').Path
$destination = (Resolve-Path -LiteralPath 'C:\Program Files\ClaudeCodeBridge\claude-bridge.exe').Path
$expected = '7A9C92453FF1DF0EEF21FFA3D328ED310132D67EDE6A52CD9525538399729F6D'
$serviceKey = 'HKLM:\SYSTEM\CurrentControlSet\Services\ClaudeCodeBridge'
$previousEnvironment = @((Get-ItemProperty -LiteralPath $serviceKey -Name Environment).Environment)
$renderer = (Get-Content -LiteralPath 'D:\dev\apps\codex-gemini-bridge\.planning\codex-capabilities-20261002\live\environment.json' -Raw | ConvertFrom-Json).pdf_renderer
if (-not (Test-Path -LiteralPath $renderer -PathType Leaf)) { throw 'Verified PDF renderer missing' }
if ($destination -ne 'C:\Program Files\ClaudeCodeBridge\claude-bridge.exe') { throw 'Unexpected target' }
$serviceInfo = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($serviceInfo.PathName -ne ('"' + $destination + '" --windows-service')) { throw 'Unexpected service path' }
if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $expected) { throw 'Release differs from tested binary' }
$backup = Join-Path $PSScriptRoot 'claude-bridge.previous.exe'
if (Test-Path -LiteralPath $backup) { throw 'Deployment backup already exists; inspect before retrying' }
$oldHash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
Copy-Item -LiteralPath $destination -Destination $backup
if ((Get-FileHash -LiteralPath $backup -Algorithm SHA256).Hash -ne $oldHash) { throw 'Backup verification failed' }
$manifest = [ordered]@{created=(Get-Date).ToString('o');source=$source;destination=$destination;backup=$backup;previous_sha256=$oldHash;release_sha256=$expected;pdf_renderer=$renderer;previous_pdf_setting=@($previousEnvironment | Where-Object { $_ -like 'CLAUDE_BRIDGE_PDFTOPPM=*' });state='backed_up'}
$manifestPath = Join-Path $PSScriptRoot 'deployment.json'
$manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding utf8
$headers = @{Authorization='Bearer ' + (Get-Content -LiteralPath 'C:\ProgramData\ClaudeCodeBridge\local-auth-token' -Raw).Trim()}
try {
    Stop-Service -Name ClaudeCodeBridge
    (Get-Service -Name ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    Copy-Item -LiteralPath $source -Destination $destination
    if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ne $expected) { throw 'Installed hash mismatch' }
    $newEnvironment = @($previousEnvironment | Where-Object { $_ -notlike 'CLAUDE_BRIDGE_PDFTOPPM=*' }) + "CLAUDE_BRIDGE_PDFTOPPM=$renderer"
    Set-ItemProperty -LiteralPath $serviceKey -Name Environment -Value ([string[]]$newEnvironment)
    Start-Service -Name ClaudeCodeBridge
    (Get-Service -Name ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $status = $null
    for ($attempt=0; $attempt -lt 20; $attempt++) {
        try { $status = Invoke-RestMethod -Uri http://127.0.0.1:18787/admin/status -Headers $headers -TimeoutSec 2; break }
        catch { Start-Sleep -Milliseconds 300 }
    }
    if ($status.status -ne 'ok' -or $status.active_profile.model -ne 'gpt-6.1-sol' -or $status.active_profile.transport -ne 'codex') { throw 'Service/provider health check failed' }
    if ($status.codex_capabilities.http_apis -notcontains 'files' -or $status.codex_capabilities.strict_tools -ne 'locally_validated_before_delivery') { throw 'New capability check failed' }
    $manifest.state = 'deployed'
    $manifest.completed = (Get-Date).ToString('o')
    $manifest.process_id = (Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'").ProcessId
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding utf8
    $status.codex_capabilities | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'capabilities.json') -Encoding utf8
    $manifest | ConvertTo-Json
} catch {
    $failure = $_.Exception.Message
    Stop-Service -Name ClaudeCodeBridge -ErrorAction SilentlyContinue
    (Get-Service -Name ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    Copy-Item -LiteralPath $backup -Destination $destination
    Set-ItemProperty -LiteralPath $serviceKey -Name Environment -Value ([string[]]$previousEnvironment)
    Start-Service -Name ClaudeCodeBridge
    $manifest.state = 'rolled_back'
    $manifest.error = $failure
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $manifestPath -Encoding utf8
    throw "Deployment failed; previous binary and service environment restored: $failure"
}
