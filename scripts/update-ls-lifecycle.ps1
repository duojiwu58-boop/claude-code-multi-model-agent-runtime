param([string]$InstallDir = (Join-Path $env:ProgramFiles 'ClaudeCodeBridge'))
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required' }
$project = Split-Path -Parent $PSScriptRoot
$backup = Join-Path $env:LOCALAPPDATA ('ClaudeCodeBridge\backups\ls-interactive-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss'))
$null = [IO.Directory]::CreateDirectory((Join-Path $backup 'scripts'))
$headers = @{Authorization='Bearer ' + [IO.File]::ReadAllText((Join-Path $InstallDir 'local-auth-token')).Trim()}
function Status { Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -NoProxy -TimeoutSec 5 }
function Wait-Ready {
    $deadline = [DateTime]::UtcNow.AddSeconds(90)
    while ([DateTime]::UtcNow -lt $deadline) {
        try {
            $s = Status
            if ($s.status -eq 'ok' -and ($s.active_profile.transport -ne 'antigravity-ls' -or $s.ls_host.status -eq 'ok')) { return $s }
        } catch {}
        Start-Sleep -Milliseconds 500
    }
    throw 'Installed bridge/LS did not become ready'
}
$before = Status
$profilePath = Join-Path $before.providers_dir 'antigravity-ls.json'
$profile = [IO.File]::ReadAllText($profilePath) | ConvertFrom-Json
if ($before.active_profile.transport -eq 'antigravity-ls' -and $before.ls_host.status -eq 'ok') {
    $hostHeaders = @{Authorization='Bearer ' + [IO.File]::ReadAllText($profile.ls.token_file).Trim()}
    $sessions = Invoke-RestMethod ($profile.ls.host_url+'/interactions') -Method Post -Headers $hostHeaders -ContentType 'application/json' -Body '{}' -NoProxy -TimeoutSec 5
    if (@($sessions.sessions | Where-Object busy).Count) { throw 'LS task is running; update deferred before stopping anything' }
}
$files = @('claude-bridge.exe','claude-ls-host.exe','claude-ls-launcher.exe','scripts/invoke-ls-session.ps1','scripts/install-ls-session-task.ps1')
foreach ($name in $files) {
    $source = if ($name.StartsWith('scripts/')) { Join-Path $project $name } else { Join-Path $project ('target/x86_64-pc-windows-msvc/release/'+$name) }
    $null = Resolve-Path -LiteralPath $source
    $target = Join-Path $InstallDir $name
    if (Test-Path -LiteralPath $target) {
        Copy-Item -LiteralPath $target -Destination (Join-Path $backup $name)
        if ((Get-FileHash -LiteralPath $target).Hash -ne (Get-FileHash -LiteralPath (Join-Path $backup $name)).Hash) { throw 'Backup mismatch' }
    }
}
Copy-Item -LiteralPath $profilePath -Destination (Join-Path $backup 'profile.json')
$shortcut = Join-Path ([Environment]::GetFolderPath('Startup')) 'ClaudeCodeBridge-LS.lnk'
if (Test-Path -LiteralPath $shortcut) { Copy-Item -LiteralPath $shortcut -Destination (Join-Path $backup 'startup.lnk') }
try {
    Stop-Service ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(40))
    # For migration only, stop the explicitly configured legacy Host via its token.
    if (Get-NetTCPConnection -LocalPort ([uri]$profile.ls.host_url).Port -State Listen -ErrorAction SilentlyContinue) {
        $hostHeaders = @{Authorization='Bearer ' + [IO.File]::ReadAllText($profile.ls.token_file).Trim()}
        $null=Invoke-RestMethod ($profile.ls.host_url+'/shutdown') -Method Post -Headers $hostHeaders -ContentType 'application/json' -Body '{}' -NoProxy -TimeoutSec 15
        $legacy=Get-Process -Name claude-ls-host,claude-ls-launcher -ErrorAction SilentlyContinue | Where-Object { $_.Path -in @((Join-Path $InstallDir 'claude-ls-host.exe'),(Join-Path $InstallDir 'claude-ls-launcher.exe')) }
        foreach($p in $legacy) { Wait-Process -Id $p.Id -Timeout 15 -ErrorAction Stop }
    }
    foreach ($name in $files) {
        $source = if ($name.StartsWith('scripts/')) { Join-Path $project $name } else { Join-Path $project ('target/x86_64-pc-windows-msvc/release/'+$name) }
        $target = Join-Path $InstallDir $name
        Copy-Item -LiteralPath $source -Destination $target
        if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $target).Hash) { throw 'Installed hash mismatch' }
    }
    $profile.ls.launch.PSObject.Properties.Remove('proxy_url')
    $profile | ConvertTo-Json -Depth 15 | Set-Content -LiteralPath $profilePath -Encoding utf8
    & (Join-Path $InstallDir 'scripts/install-ls-session-task.ps1') -InstallDir $InstallDir
    if (Test-Path -LiteralPath $shortcut) { Remove-Item -LiteralPath $shortcut }
    Start-Service ClaudeCodeBridge
    $after = Wait-Ready
    if ($after.active_profile.file -ne $before.active_profile.file) { throw 'Active route changed during update' }
    @{status='installed';backup=$backup;active=$after.active_profile.file;ls=$after.ls_host;hashes=@($files | ForEach-Object { @{file=$_;sha256=(Get-FileHash -LiteralPath (Join-Path $InstallDir $_)).Hash} })} | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $backup 'deployment.json') -Encoding utf8
    Write-Output "Installed and health verified. Backup: $backup"
} catch {
    $failure = $_.Exception.Message
    Stop-Service ClaudeCodeBridge -ErrorAction SilentlyContinue
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(40))
    foreach ($name in $files) {
        $saved = Join-Path $backup $name
        if (Test-Path -LiteralPath $saved) { Copy-Item -LiteralPath $saved -Destination (Join-Path $InstallDir $name) }
    }
    Copy-Item -LiteralPath (Join-Path $backup 'profile.json') -Destination $profilePath
    # Never restart a legacy launcher with a proxy override. Recovery is managed
    # mode only; preserve the backup for manual recovery if older binaries fail.
    Start-Service ClaudeCodeBridge
    try { $null=Wait-Ready } catch { throw "Update failed: $failure. Files restored but health is unavailable. Backup: $backup" }
    throw "Update rolled back and previous health verified: $failure. Backup: $backup"
}
