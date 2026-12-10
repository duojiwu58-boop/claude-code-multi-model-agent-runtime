[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateNotNullOrEmpty()]
    [string]$Prompt,

    [string]$WorkspaceRoot = (Split-Path -Parent $PSScriptRoot),

    [string]$WorkspaceFile,

    [switch]$NoLaunch
)

$ErrorActionPreference = 'Stop'

$resolvedWorkspace = (Resolve-Path -LiteralPath $WorkspaceRoot).Path
$resolvedWorkspaceFile = if ($WorkspaceFile) {
    (Resolve-Path -LiteralPath $WorkspaceFile).Path
} else {
    (Resolve-Path -LiteralPath (Join-Path $resolvedWorkspace '.cargo\claude-visible.code-workspace')).Path
}

$driver = Get-ChildItem -LiteralPath (Join-Path $env:USERPROFILE '.vscode\extensions') -Directory -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -like 'codex-local.claude-visible-driver-*' } |
    Select-Object -First 1
if (-not $driver) {
    throw 'Claude Visible driver is not installed. Run scripts\install-claude-visible.ps1 first.'
}

if (-not $NoLaunch) {
    $codeCommand = Join-Path $env:LOCALAPPDATA 'Programs\Microsoft VS Code\bin\code.cmd'
    if (-not (Test-Path -LiteralPath $codeCommand)) {
        throw "VS Code command was not found: $codeCommand"
    }

    $commandLine = '"' + $codeCommand + '" --new-window "' + $resolvedWorkspaceFile + '"'
    & cmd.exe /d /s /c $commandLine
    if ($LASTEXITCODE -ne 0) {
        throw "VS Code failed to open the visible workspace (exit $LASTEXITCODE)."
    }
}

$requestPath = Join-Path $resolvedWorkspace '.claude-visible-request.json'
$temporaryPath = "$requestPath.tmp"
$request = [ordered]@{
    id = [guid]::NewGuid().ToString('D')
    createdAt = (Get-Date).ToUniversalTime().ToString('o')
    prompt = $Prompt
}

$json = $request | ConvertTo-Json -Depth 4
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)
[System.IO.File]::WriteAllText($temporaryPath, $json, $utf8NoBom)
Move-Item -LiteralPath $temporaryPath -Destination $requestPath -Force

[pscustomobject]@{
    RequestId = $request.id
    RequestPath = $requestPath
    SubmittedAt = $request.createdAt
    VisibleWorkspace = $resolvedWorkspaceFile
}
