$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required' }
$project = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:ProgramFiles 'ClaudeCodeBridge'
$out = Join-Path $project 'docs/validation/2026-11-26-ls-native-input-installed'
$null = [IO.Directory]::CreateDirectory($out)
$backup = Join-Path $env:LOCALAPPDATA ('ClaudeCodeBridge/backups/ls-native-input-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss'))
$null = [IO.Directory]::CreateDirectory((Join-Path $backup 'scripts'))
$service = Get-CimInstance Win32_Service -Filter "Name='ClaudeCodeBridge'"
if ($service.PathName -ne ('"' + $install + '\claude-bridge.exe" --windows-service')) { throw 'Unexpected service target' }
$headers = @{Authorization='Bearer ' + [IO.File]::ReadAllText((Join-Path $install 'local-auth-token')).Trim()}
function Post($path,$body) {
    Invoke-RestMethod ('http://127.0.0.1:18787'+$path) -Method Post -Headers $headers -Body ($body | ConvertTo-Json -Depth 15 -Compress) -ContentType 'application/json; charset=utf-8' -NoProxy -TimeoutSec 15
}
function Status { Invoke-RestMethod 'http://127.0.0.1:18787/admin/status' -Headers $headers -NoProxy -TimeoutSec 10 }
$before=Status
$interactions=Post '/admin/ls/interactions' @{profile='antigravity-ls.json'}
if (@($interactions.sessions | Where-Object busy).Count) { throw 'Active LS task; no files or services changed' }
$resume=@($interactions.sessions | Where-Object { -not $_.uncertain } | ForEach-Object session)
$files=@(
 @{source=(Join-Path $project 'target/x86_64-pc-windows-msvc/release/claude-bridge.exe');name='claude-bridge.exe'},
 @{source=(Join-Path $project 'target/x86_64-pc-windows-msvc/release/claude-ls-host.exe');name='claude-ls-host.exe'},
 @{source=(Join-Path $project 'docs/ANTIGRAVITY_LS.md');name='ANTIGRAVITY_LS.md'}
)
$retired=@('scripts/invoke-ls-claude.py','ls-original-input.token')
foreach ($file in $files) {
 $null=Resolve-Path -LiteralPath $file.source
 $target=[IO.Path]::GetFullPath((Join-Path $install $file.name))
 if (-not $target.StartsWith($install+'\',[StringComparison]::OrdinalIgnoreCase)) { throw 'Target escaped installation' }
 Copy-Item -LiteralPath $target -Destination (Join-Path $backup $file.name)
 if ((Get-FileHash -LiteralPath $target).Hash -ne (Get-FileHash -LiteralPath (Join-Path $backup $file.name)).Hash) { throw 'Backup mismatch' }
}
foreach ($name in $retired) {
 $target=Join-Path $install $name
 if (Test-Path -LiteralPath $target) { Copy-Item -LiteralPath $target -Destination (Join-Path $backup $name) }
}
$record=@{backup=$backup;state='prepared';resume=@()}
function Stop-Installed {
 Stop-Service ClaudeCodeBridge
 (Get-Service ClaudeCodeBridge).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30))
 & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Stop
 foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name='claude-ls-launcher.exe'" | Where-Object ExecutablePath -EQ (Join-Path $install 'claude-ls-launcher.exe'))) {
  Wait-Process -Id $p.ProcessId -Timeout 15 -ErrorAction SilentlyContinue
  if (Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue) { throw 'Owned LS launcher has not stopped' }
 }
}
function Start-Installed {
 & (Join-Path $install 'scripts/manage-ls-host.ps1') -Action Start
 Start-Service ClaudeCodeBridge
 (Get-Service ClaudeCodeBridge).WaitForStatus('Running',[TimeSpan]::FromSeconds(30))
 $ready=$false
 for ($i=0;$i -lt 50;$i++) {
  try { $status=Status; $health=Post '/admin/ls/status' @{profile='antigravity-ls.json'}; if ($status.status -eq 'ok' -and $health.status -eq 'ok') {$ready=$true;break} } catch { }
  Start-Sleep -Milliseconds 400
 }
 if (-not $ready) { throw 'Bridge/LS health verification failed' }
 if ($status.active_profile.file -ne $before.active_profile.file) { throw 'Routing changed' }
}
try {
 Stop-Installed
 foreach ($file in $files) {
  Copy-Item -LiteralPath $file.source -Destination (Join-Path $install $file.name)
  if ((Get-FileHash -LiteralPath $file.source).Hash -ne (Get-FileHash -LiteralPath (Join-Path $install $file.name)).Hash) { throw 'Deployed file hash mismatch' }
 }
 Start-Installed
 foreach ($name in $retired) {
  $target=[IO.Path]::GetFullPath((Join-Path $install $name))
  if (-not $target.StartsWith($install+'\',[StringComparison]::OrdinalIgnoreCase)) { throw 'Retired path escaped installation' }
  if (Test-Path -LiteralPath $target) { Remove-Item -LiteralPath $target }
  if (Test-Path -LiteralPath $target) { throw 'Legacy entry retirement failed' }
 }
 foreach ($session in $resume) {
  try { $r=Post '/admin/ls/resume' @{profile='antigravity-ls.json';session=$session}; if ($r.replayed) {throw 'Unexpected replay'}; $record.resume+=@{session=$session;resumed=$true} }
  catch {$record.resume+=@{session=$session;resumed=$false;error=$_.Exception.Message}}
 }
 $record.state='deployed';$record.service='Running';$record.host='ok';$record.retired=$retired
 $record.files=@($files | ForEach-Object { @{name=$_.name;sha256=(Get-FileHash -LiteralPath (Join-Path $install $_.name)).Hash} })
} catch {
 $failure=$_.Exception.Message
 Stop-Installed
 foreach ($file in $files) {Copy-Item -LiteralPath (Join-Path $backup $file.name) -Destination (Join-Path $install $file.name)}
 foreach ($name in $retired) {if (Test-Path -LiteralPath (Join-Path $backup $name)) {Copy-Item -LiteralPath (Join-Path $backup $name) -Destination (Join-Path $install $name)}}
 Start-Installed
 $record.state='rolled_back';$record.error=$failure
 throw
} finally {
 $record | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $out 'deployment.json') -Encoding utf8
}
Write-Output 'Rust bridge/Host deployed; legacy Python entry retired; health and hashes verified.'
