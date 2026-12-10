$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'local-auth.ps1')

$fixtureRoot = Join-Path ([IO.Path]::GetTempPath()) ('bridge-auth-test-' + [Guid]::NewGuid().ToString('N'))
$originalEnvironment = @{}
foreach ($name in @('ProgramData', 'GEMINI_BRIDGE_LOCAL_TOKEN', 'GEMINI_BRIDGE_LOCAL_TOKEN_FILE')) {
    $originalEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}

# Isolate service discovery from the machine's installed service and credentials.
function Get-ItemPropertyValue {
    param($LiteralPath, $Name, $ErrorAction)
    if ($LiteralPath -ne 'HKLM:\SYSTEM\CurrentControlSet\Services\ClaudeCodeBridge' -or $Name -ne 'Environment') {
        throw 'Unexpected registry access in token resolver test'
    }
    return $script:fixtureServiceEnvironment
}

try {
    $env:ProgramData = Join-Path $fixtureRoot 'program-data'
    $env:GEMINI_BRIDGE_LOCAL_TOKEN = $null
    $env:GEMINI_BRIDGE_LOCAL_TOKEN_FILE = $null
    $paths = @(
        (Join-Path $fixtureRoot 'explicit-token'),
        (Join-Path $fixtureRoot 'environment-token'),
        (Join-Path $fixtureRoot 'registered-token'),
        (Join-Path $env:ProgramData 'ClaudeCodeBridge\local-auth-token'),
        (Join-Path $fixtureRoot 'service\local-auth-token'),
        (Join-Path $fixtureRoot 'target\local-auth-token')
    )
    for ($index = 0; $index -lt $paths.Count; $index++) {
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($paths[$index])) | Out-Null
        [IO.File]::WriteAllText($paths[$index], ('fixture-token-' + $index + '-' + ('x' * 32)))
    }
    $script:fixtureServiceEnvironment = @('GEMINI_BRIDGE_LOCAL_TOKEN_FILE=' + $paths[2])
    $env:GEMINI_BRIDGE_LOCAL_TOKEN_FILE = $paths[1]
    if ((Get-BridgeLocalAuthToken -ProjectDir $fixtureRoot -TokenFile $paths[0]) -ne [IO.File]::ReadAllText($paths[0])) {
        throw 'Explicit token path did not win'
    }
    if ((Get-BridgeLocalAuthToken -ProjectDir $fixtureRoot) -ne [IO.File]::ReadAllText($paths[1])) {
        throw 'Environment token path did not win'
    }
    $env:GEMINI_BRIDGE_LOCAL_TOKEN_FILE = $null
    if ((Get-BridgeLocalAuthToken -ProjectDir $fixtureRoot) -ne [IO.File]::ReadAllText($paths[2])) {
        throw 'Registered service token path did not win'
    }
    $script:fixtureServiceEnvironment = @()
    foreach ($index in 3..5) {
        if ((Get-BridgeLocalAuthToken -ProjectDir $fixtureRoot) -ne [IO.File]::ReadAllText($paths[$index])) {
            throw "Token fallback failed at index $index"
        }
        Remove-Item -LiteralPath $paths[$index]
    }
    $env:GEMINI_BRIDGE_LOCAL_TOKEN = 'fixture-environment-token-' + ('x' * 32)
    if ((Get-BridgeLocalAuthToken -ProjectDir $fixtureRoot) -ne $env:GEMINI_BRIDGE_LOCAL_TOKEN) {
        throw 'Environment token value did not win'
    }
    Write-Output 'Local authentication path regression checks passed.'
}
finally {
    foreach ($entry in $originalEnvironment.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process')
    }
    $resolvedRoot = [IO.Path]::GetFullPath($fixtureRoot)
    $temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if (-not $resolvedRoot.StartsWith($temporaryRoot, [StringComparison]::OrdinalIgnoreCase) -or
        -not ([IO.Path]::GetFileName($resolvedRoot).StartsWith('bridge-auth-test-'))) {
        throw 'Refusing cleanup outside the authentication fixture directory'
    }
    if (Test-Path -LiteralPath $resolvedRoot) {
        Remove-Item -LiteralPath $resolvedRoot -Recurse
    }
    if (Test-Path -LiteralPath $resolvedRoot) { throw 'Authentication fixture cleanup failed' }
}
