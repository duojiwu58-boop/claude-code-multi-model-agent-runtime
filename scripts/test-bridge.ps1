param(
    [int]$Port = 18787,
    [string]$LocalTokenFile
)

$ErrorActionPreference = 'Stop'
$projectDir = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'local-auth.ps1')
$localAuthToken = Get-BridgeLocalAuthToken `
    -ProjectDir $projectDir `
    -TokenFile $LocalTokenFile
$headers = New-BridgeAuthorizationHeaders -Token $localAuthToken
$headers['Content-Type'] = 'application/json'

$root = "http://127.0.0.1:$Port"
$status = Invoke-RestMethod -Uri "$root/admin/status" -Headers $headers -TimeoutSec 5
if (-not $status.active_profile.file) { throw 'Select a native provider first.' }
$probe = Invoke-RestMethod -Method Post -Uri "$root/admin/profiles/test" -Headers $headers `
    -Body (@{ file = $status.active_profile.file } | ConvertTo-Json) -TimeoutSec 75
if ($probe.status -ne 'ok') { throw "Native probe failed: $($probe.error.message)" }
$probe
