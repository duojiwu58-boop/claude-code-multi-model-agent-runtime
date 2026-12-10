[CmdletBinding()]
param(
    [string]$ClaudeExtensionRoot,

    [string]$DriverSource = (Join-Path (Split-Path -Parent $PSScriptRoot) 'vscode-claude-visible-driver')
)

$ErrorActionPreference = 'Stop'
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$extensionsRoot = Join-Path $env:USERPROFILE '.vscode\extensions'

if (-not $ClaudeExtensionRoot) {
    $ClaudeExtensionRoot = Get-ChildItem -LiteralPath $extensionsRoot -Directory -ErrorAction Stop |
        Where-Object { $_.Name -like 'anthropic.claude-code-*' } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}
if (-not $ClaudeExtensionRoot) {
    throw 'No installed Anthropic Claude Code extension was found.'
}

$packagePath = Join-Path $ClaudeExtensionRoot 'package.json'
$webviewPath = Join-Path $ClaudeExtensionRoot 'webview\index.js'
$extensionPath = Join-Path $ClaudeExtensionRoot 'extension.js'
foreach ($path in @($packagePath, $webviewPath, $extensionPath)) {
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Required Claude Code extension file was not found: $path"
    }
}

function Add-UniquePatch {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$OldText,
        [Parameter(Mandatory)][string]$NewText,
        [Parameter(Mandatory)][string]$Description
    )

    $text = [System.IO.File]::ReadAllText($Path, $script:utf8NoBom)
    if ($text.Contains($NewText)) {
        return $false
    }

    $matchCount = ([regex]::Matches($text, [regex]::Escape($OldText))).Count
    if ($matchCount -ne 1) {
        throw "$Description is not compatible with this Claude Code build (matches: $matchCount)."
    }

    $backupPath = "$Path.codex-visible-backup"
    if (-not (Test-Path -LiteralPath $backupPath)) {
        Copy-Item -LiteralPath $Path -Destination $backupPath -ErrorAction Stop
    }

    [System.IO.File]::WriteAllText(
        $Path,
        $text.Replace($OldText, $NewText),
        $script:utf8NoBom
    )
    return $true
}

$oldExpose = 'setInputText:F5}),[X,g1,V0,F5])'
$newExpose = 'setInputText:F5,submit:()=>E5()}),[X,g1,V0,F5])'
$oldInitialPrompt = 'Z1(()=>{if(A5)q.current?.setInputText(A5),$.initialPrompt.value=void 0},[$,A5])'
$newInitialPrompt = 'Z1(()=>{if(A5){let g=A5.startsWith("__CODEX_AUTOSUBMIT__"),Q1=g?A5.slice("__CODEX_AUTOSUBMIT__".length):A5;q.current?.setInputText(Q1);if(g)setTimeout(()=>q.current?.submit(),100)}$.initialPrompt.value=void 0},[$,A5])'
$oldWebviewUri = 'G=$.asWebviewUri(W),K=m4.Uri.joinPath(this.extensionUri,"webview","index.css")'
$newWebviewUri = 'G=$.asWebviewUri(W).with({query:"codex-visible=1"}),K=m4.Uri.joinPath(this.extensionUri,"webview","index.css")'

$changes = @(
    Add-UniquePatch -Path $webviewPath -OldText $oldExpose -NewText $newExpose -Description 'Claude input submit exposure'
    Add-UniquePatch -Path $webviewPath -OldText $oldInitialPrompt -NewText $newInitialPrompt -Description 'Claude initial prompt auto-submit hook'
    Add-UniquePatch -Path $extensionPath -OldText $oldWebviewUri -NewText $newWebviewUri -Description 'Claude webview cache-buster'
)

$driverPackagePath = Join-Path $DriverSource 'package.json'
$driverPackage = Get-Content -LiteralPath $driverPackagePath -Raw | ConvertFrom-Json
$driverDestination = Join-Path $extensionsRoot "$($driverPackage.publisher).$($driverPackage.name)-$($driverPackage.version)"
if (-not (Test-Path -LiteralPath $driverDestination)) {
    New-Item -ItemType Directory -Path $driverDestination | Out-Null
}
foreach ($name in @('package.json', 'extension.js')) {
    Copy-Item -LiteralPath (Join-Path $DriverSource $name) -Destination (Join-Path $driverDestination $name) -Force
}

$node = Get-Command node.exe -ErrorAction Stop
& $node.Source --check $webviewPath
if ($LASTEXITCODE -ne 0) {
    throw 'Patched Claude webview failed the JavaScript syntax check.'
}
& $node.Source --check $extensionPath
if ($LASTEXITCODE -ne 0) {
    throw 'Patched Claude extension host failed the JavaScript syntax check.'
}
& $node.Source --check (Join-Path $driverDestination 'extension.js')
if ($LASTEXITCODE -ne 0) {
    throw 'Claude Visible driver failed the JavaScript syntax check.'
}

$claudePackage = Get-Content -LiteralPath $packagePath -Raw | ConvertFrom-Json
[pscustomobject]@{
    ClaudeExtension = $ClaudeExtensionRoot
    ClaudeVersion = $claudePackage.version
    ClaudeFilesChanged = @($changes | Where-Object { $_ }).Count
    DriverInstalled = $driverDestination
    RestartRequired = $true
}
