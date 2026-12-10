param([switch]$RehearseRollback)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required' }
$project = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:ProgramFiles 'ClaudeCodeBridge'
$recordDir = Join-Path $project 'docs/validation/2026-11-26-ls-m5-install'
$null = [IO.Directory]::CreateDirectory($recordDir)
if (Test-Path -LiteralPath (Join-Path $recordDir 'deployment.json')) {
    Copy-Item -LiteralPath (Join-Path $recordDir 'deployment.json') -Destination (Join-Path $recordDir ('previous-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '.json'))
}
$backup = Join-Path $env:LOCALAPPDATA ('ClaudeCodeBridge/backups/ls-m5-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss'))
$null = [IO.Directory]::CreateDirectory($backup)
$service = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($service.PathName -ne ('"' + $install + '\claude-bridge.exe" --windows-service')) { throw 'Unexpected service path' }
$headers = @{Authorization='Bearer ' + [IO.File]::ReadAllText((Join-Path $install 'local-auth-token')).Trim()}
function Status { Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -NoProxy -TimeoutSec 8 }
function Post($Path, $Body) { Invoke-RestMethod ('http://127.0.0.1:18787' + $Path) -Method Post -Headers $headers -Body ($Body | ConvertTo-Json -Depth 20 -Compress) -ContentType 'application/json; charset=utf-8' -NoProxy -TimeoutSec 180 }
function Start-Bridge {
    Start-Service ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
    for ($i=0; $i -lt 30; $i++) {
        try { $s = Status; if ($s.status -eq 'ok') { return $s } } catch { }
        Start-Sleep -Milliseconds 300
    }
    throw 'Installed bridge health failed'
}
function Stop-Bridge {
    Stop-Service ClaudeCodeBridge
    (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
}
$before = Status
if ($before.status -ne 'ok') { throw 'Unhealthy before update' }
if (@(Get-CimInstance Win32_Process -Filter "Name='ClaudeBridgeManager.exe'" | Where-Object ExecutablePath -EQ (Join-Path $install 'ClaudeBridgeManager.exe')).Count) { throw 'Installed GUI is running' }
if (Get-NetTCPConnection -LocalPort 18791 -State Listen -ErrorAction SilentlyContinue) { throw 'Host port already owned' }
$envLines = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\ClaudeCodeBridge' -Name Environment).Environment
$statePath = ($envLines | Where-Object { $_.StartsWith('GEMINI_BRIDGE_STATE_FILE=') }).Substring('GEMINI_BRIDGE_STATE_FILE='.Length)
$profilePath = Join-Path $before.providers_dir 'antigravity-ls.json'
if (Test-Path -LiteralPath $profilePath) { throw 'Existing LS profile requires explicit migration' }
$files = @(
    @{source=(Join-Path $project 'target/x86_64-pc-windows-msvc/release/claude-bridge.exe'); destination=(Join-Path $install 'claude-bridge.exe')},
    @{source=(Join-Path $project 'target/x86_64-pc-windows-msvc/release/claude-ls-host.exe'); destination=(Join-Path $install 'claude-ls-host.exe')},
    @{source=(Join-Path $project 'target/x86_64-pc-windows-msvc/release/claude-ls-launcher.exe'); destination=(Join-Path $install 'claude-ls-launcher.exe')},
    @{source=(Join-Path $project 'ClaudeBridgeManager.exe'); destination=(Join-Path $install 'ClaudeBridgeManager.exe')}
)
foreach ($name in @('start-ls-host.ps1','manage-ls-host.ps1')) {
    $files += @{source=(Join-Path $project ('scripts/' + $name)); destination=(Join-Path $install ('scripts/' + $name))}
}
$files += @{source=(Join-Path $project 'docs/ANTIGRAVITY_LS.md'); destination=(Join-Path $install 'ANTIGRAVITY_LS.md')}
foreach ($file in $files) {
    $null = Resolve-Path -LiteralPath $file.source
    $target = [IO.Path]::GetFullPath($file.destination)
    if (-not $target.StartsWith($install + '\',[StringComparison]::OrdinalIgnoreCase)) { throw 'Target escaped installation' }
    $file.existed = Test-Path -LiteralPath $target
    $file.saved = Join-Path $backup ([IO.Path]::GetFileName($target))
    if ($file.existed) {
        Copy-Item -LiteralPath $target -Destination $file.saved
        if ((Get-FileHash -LiteralPath $target).Hash -ne (Get-FileHash -LiteralPath $file.saved).Hash) { throw 'Backup mismatch' }
    }
}
Copy-Item -LiteralPath $statePath -Destination (Join-Path $backup 'bridge-state.json')
$legacyDir = Join-Path $backup 'legacy-agy'
$null = [IO.Directory]::CreateDirectory($legacyDir)
$legacy = @(Get-ChildItem -LiteralPath $before.providers_dir -Filter '*.json' | Where-Object { ([IO.File]::ReadAllText($_.FullName) | ConvertFrom-Json).protocol -eq 'agy' })
foreach ($item in $legacy) {
    if ([IO.Path]::GetDirectoryName($item.FullName) -ne $before.providers_dir) { throw 'Legacy profile escaped provider directory' }
    Copy-Item -LiteralPath $item.FullName -Destination (Join-Path $legacyDir $item.Name)
    if ((Get-FileHash -LiteralPath $item.FullName).Hash -ne (Get-FileHash -LiteralPath (Join-Path $legacyDir $item.Name)).Hash) { throw 'Legacy backup mismatch' }
}
$manifest = @{state='backed_up';backup=$backup;original_profile=$before.active_profile.file;files=$files;state_path=$statePath;profile_path=$profilePath;archived_agy=@($legacy.Name)}
function Save-Record { $manifest | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $recordDir 'deployment.json') -Encoding utf8 }
function Replace-Files {
    foreach ($item in $legacy) {
        if (Test-Path -LiteralPath $item.FullName) { Remove-Item -LiteralPath $item.FullName }
    }
    foreach ($file in $files) {
        Copy-Item -LiteralPath $file.source -Destination $file.destination
        if ((Get-FileHash -LiteralPath $file.source).Hash -ne (Get-FileHash -LiteralPath $file.destination).Hash) { throw 'Installed hash mismatch' }
    }
}
function Restore-Files {
    foreach ($item in $legacy) { Copy-Item -LiteralPath (Join-Path $legacyDir $item.Name) -Destination $item.FullName }
    foreach ($file in $files) {
        if ($file.existed) {
            Copy-Item -LiteralPath $file.saved -Destination $file.destination
            if ((Get-FileHash -LiteralPath $file.saved).Hash -ne (Get-FileHash -LiteralPath $file.destination).Hash) { throw 'Restored hash mismatch' }
        } elseif (Test-Path -LiteralPath $file.destination) { Remove-Item -LiteralPath $file.destination }
    }
    Copy-Item -LiteralPath (Join-Path $backup 'bridge-state.json') -Destination $statePath
}
Save-Record
$hostInstalled = $false
$testRoot = Join-Path ([IO.Path]::GetTempPath()) ('bridge-m5-installed-' + [Guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($testRoot)
try {
    Stop-Bridge
    Replace-Files
    $after = Start-Bridge
    if ($after.active_profile.file -ne $before.active_profile.file) { throw 'Routing changed during update' }
    if ($RehearseRollback) {
        Stop-Bridge
        Restore-Files
        $restored = Start-Bridge
        if ($restored.active_profile.file -ne $before.active_profile.file) { throw 'Rollback route mismatch' }
        $manifest.rollback_rehearsed = $true
        Save-Record
        Stop-Bridge
        Replace-Files
        $null = Start-Bridge
    }
    $hostInstalled = $true
    & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Install -InstallDir $install
    $tokenFile = Join-Path $env:LOCALAPPDATA 'ClaudeCodeBridge/ls-host.token'
    $hostHealth = $null
    for ($i=0; $i -lt 90; $i++) {
        try {
            $hostHeaders = @{Authorization='Bearer ' + [IO.File]::ReadAllText($tokenFile).Trim()}
            $hostHealth = Invoke-RestMethod 'http://127.0.0.1:18791/health' -Method Post -Headers $hostHeaders -Body '{}' -ContentType 'application/json' -NoProxy -TimeoutSec 2
            break
        } catch { Start-Sleep -Milliseconds 500 }
    }
    if ($null -eq $hostHealth) { throw 'User Host failed startup' }
    $profile = @{name='Antigravity LS';protocol='antigravity-ls';model=$hostHealth.models.defaultAgentModelId;ls=@{host_url='http://127.0.0.1:18791';token_file=$tokenFile;workspace=$testRoot;permission_mode='turbo';timeout_seconds=180}}
    $profile | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $profilePath -Encoding utf8
    $null = Post '/admin/reload-profiles' @{}
    $null = Post '/admin/active-profile' @{file='antigravity-ls.json'}
    $status = Status
    if ($status.ls_host.status -ne 'ok' -or $status.ls_host.mode -ne 'turbo' -or -not $status.ls_host.auto_approve -or $status.ls_host.groups.Count -lt 1) { throw 'Installed LS controls unavailable' }
    $marker = 'M5_INSTALLED_' + [Guid]::NewGuid().ToString('N')
    $prompt = '在当前工作区创建 installed-check.txt，内容必须是 ' + $marker + '，然后读取确认并回答该内容。'
    $response = Post '/v1/messages' @{model='bridge';max_tokens=4096;messages=@(@{role='user';content=$prompt})}
    $output = Join-Path $testRoot 'installed-check.txt'
    if ([IO.File]::ReadAllText($output).Trim() -ne $marker -or ($response.content.text -join '') -notlike ('*' + $marker + '*')) { throw 'Installed task output mismatch' }
    $manifest.installed_file_sha256 = (Get-FileHash -LiteralPath $output).Hash
    $profile.ls.workspace = $project
    $profile | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $profilePath -Encoding utf8
    $null = Post '/admin/reload-profiles' @{}
    $manifest.state='deployed'
    $manifest.model=$profile.model
    $manifest.workspace=$project
    $manifest.host_instance=$hostHealth.instance
    $manifest.startup_shortcut=Test-Path -LiteralPath (Join-Path ([Environment]::GetFolderPath('Startup')) 'ClaudeCodeBridge-LS.lnk')
    $manifest.installed_hashes=@($files | ForEach-Object { @{path=$_.destination;sha256=(Get-FileHash -LiteralPath $_.destination).Hash} })
    $manifest.service_pid=(Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'").ProcessId
    $manifest.completed=[DateTime]::UtcNow.ToString('o')
    Save-Record
    # This exact root was created by this run. No engine or user data is inside.
    if ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($testRoot)).TrimEnd('\') -ne [IO.Path]::GetTempPath().TrimEnd('\')) { throw 'Cleanup scope mismatch' }
    Remove-Item -LiteralPath $testRoot -Recurse
    Write-Output "Installed and verified. Record: $recordDir"
} catch {
    $failure = $_.Exception.Message
    $manifest.state='failed'; $manifest.error=$failure; Save-Record
    if ($hostInstalled) { & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Uninstall -InstallDir $install }
    Stop-Bridge
    if (Test-Path -LiteralPath $profilePath) { Remove-Item -LiteralPath $profilePath }
    Restore-Files
    $restored = Start-Bridge
    if ($restored.active_profile.file -ne $before.active_profile.file) { throw 'Rollback health/profile mismatch' }
    $manifest.state='rolled_back'; Save-Record
    throw "M5 deployment failed; previous installation restored: $failure"
}
