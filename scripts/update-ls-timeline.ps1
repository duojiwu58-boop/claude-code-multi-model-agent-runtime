$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required' }
$project = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:ProgramFiles 'ClaudeCodeBridge'
$out = Join-Path $project 'docs/validation/2026-11-26-ls-timeline-installed'
$null = [IO.Directory]::CreateDirectory($out)
$backup = Join-Path $env:LOCALAPPDATA ('ClaudeCodeBridge/backups/ls-timeline-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss'))
$null = [IO.Directory]::CreateDirectory($backup)
$headers = @{Authorization='Bearer ' + [IO.File]::ReadAllText((Join-Path $install 'local-auth-token')).Trim()}
$hostHeaders = @{Authorization='Bearer ' + [IO.File]::ReadAllText((Join-Path $env:LOCALAPPDATA 'ClaudeCodeBridge/ls-host.token')).Trim()}
function Host-Post($path,$body) { Invoke-RestMethod ('http://127.0.0.1:18791'+$path) -Method Post -Headers $hostHeaders -ContentType 'application/json' -Body ($body | ConvertTo-Json -Depth 8) -NoProxy -ConnectionTimeoutSeconds 2 -OperationTimeoutSeconds 20 }
$before = Host-Post '/interactions' @{}
if (@($before.sessions | Where-Object busy).Count) { throw 'Active LS task; update deferred before stopping anything' }
$resume = @($before.sessions | Where-Object { -not $_.uncertain } | ForEach-Object session)
$files = @('claude-bridge.exe','claude-ls-host.exe','claude-ls-launcher.exe','scripts/start-ls-host.ps1','scripts/manage-ls-host.ps1')
$null = [IO.Directory]::CreateDirectory((Join-Path $backup 'scripts'))
foreach ($name in $files) {
    Copy-Item -LiteralPath (Join-Path $install $name) -Destination (Join-Path $backup $name)
    if ((Get-FileHash -LiteralPath (Join-Path $install $name)).Hash -ne (Get-FileHash -LiteralPath (Join-Path $backup $name)).Hash) { throw 'Backup mismatch' }
}
function Start-Installed {
    $null = & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Start
    $ready=$false
    for ($i=0; $i -lt 80; $i++) {
        try { $health=Host-Post '/health' @{}; if ($health.status -eq 'ok') { $ready=$true; break } } catch { }
        Start-Sleep -Milliseconds 500
    }
    if (-not $ready) { throw 'Host startup failed' }
    Start-Service ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    $status=Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -NoProxy -TimeoutSec 10
    $lsStatus = Invoke-RestMethod 'http://127.0.0.1:18787/admin/ls/status' -Method Post -Headers $headers -ContentType 'application/json' -Body '{"profile":"antigravity-ls.json"}' -NoProxy -TimeoutSec 10
    if ($lsStatus.status -ne 'ok') { throw 'Installed service cannot reach Host' }
    return $status
}
$record=@{backup=$backup;state='backed_up';resume=@()}
try {
    Stop-Service ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Stop
    $launchers = @(Get-CimInstance Win32_Process -Filter "Name='claude-ls-launcher.exe'" | Where-Object ExecutablePath -EQ (Join-Path $install 'claude-ls-launcher.exe'))
    foreach ($launcher in $launchers) {
        Wait-Process -Id $launcher.ProcessId -Timeout 15 -ErrorAction SilentlyContinue
        if (Get-Process -Id $launcher.ProcessId -ErrorAction SilentlyContinue) { throw 'LS launcher has not exited' }
    }
    foreach ($name in $files) {
        $source=if ($name.StartsWith('scripts/')) { Join-Path $project $name } else { Join-Path $project ('target/x86_64-pc-windows-msvc/release/'+$name) }
        $target=Join-Path $install $name
        Copy-Item -LiteralPath $source -Destination $target
        if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $target).Hash) { throw 'Installed hash mismatch' }
    }
    $status=Start-Installed
    # Explicit deployment recovery is passive: resume never resends a user turn.
    foreach ($session in $resume) {
        try {
            $result=Host-Post '/resume' @{session=$session}
            if ($result.replayed) { throw 'Unexpected replay' }
            $record.resume+=@{session=$session;resumed=$true;uncertain=$result.uncertain}
        } catch { $record.resume+=@{session=$session;resumed=$false;error=$_.Exception.Message} }
    }
    $record.state='deployed'
    $record.model=$status.active_profile.model
    $record.files=@($files | ForEach-Object { @{name=$_;sha256=(Get-FileHash -LiteralPath (Join-Path $install $_)).Hash} })
    $record | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $out 'deployment.json') -Encoding utf8
    Write-Output 'Installed bridge and Host updated; health verified'
} catch {
    $failure=$_.Exception.Message
    Stop-Service ClaudeCodeBridge -ErrorAction SilentlyContinue
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
    & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Stop
    $launchers = @(Get-CimInstance Win32_Process -Filter "Name='claude-ls-launcher.exe'" | Where-Object ExecutablePath -EQ (Join-Path $install 'claude-ls-launcher.exe'))
    foreach ($launcher in $launchers) {
        Wait-Process -Id $launcher.ProcessId -Timeout 15 -ErrorAction SilentlyContinue
        if (Get-Process -Id $launcher.ProcessId -ErrorAction SilentlyContinue) { throw 'LS launcher has not exited' }
    }
    foreach ($name in $files) { Copy-Item -LiteralPath (Join-Path $backup $name) -Destination (Join-Path $install $name) }
    $null=Start-Installed
    $record.state='rolled_back'; $record.error=$failure
    $record | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $out 'deployment.json') -Encoding utf8
    throw "Timeline update rolled back: $failure"
}
