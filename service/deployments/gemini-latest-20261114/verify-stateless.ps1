$ErrorActionPreference='Stop'
$root=Join-Path $PSScriptRoot 'isolated-live'
New-Item -ItemType Directory -Path (Join-Path $root 'providers') -Force | Out-Null
$profile=Get-Content -LiteralPath 'C:\Users\bobwu\.claude\bridge-providers\gemini-4.json' -Raw | ConvertFrom-Json -AsHashtable
$key=$profile.api_key
$null=$profile.Remove('api_key')
$profile.bridge_managed_credentials=$true
$null=$profile.Remove('reasoning_effort')
$profile.model='gemini-4-hydrogen'
$profile.capabilities.gemini_store=$false
$profile.capabilities.gemini_builtin_tools=@()
$profile.capabilities.default_reasoning_effort='low'
$profile.capabilities.include_thoughts=$true
$profile.proxy='http://127.0.0.1:1080'
$profile | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $root 'providers\stateless.json') -Encoding utf8
$token=[Guid]::NewGuid().ToString('N')+[Guid]::NewGuid().ToString('N')
$envMap=@{
    GEMINI_BRIDGE_LISTEN='127.0.0.1:18798'; GEMINI_BRIDGE_LOCAL_TOKEN=$token
    GEMINI_BRIDGE_STATE_FILE=(Join-Path $root 'state.json')
    CLAUDE_SETTINGS_DIR=$root; CLAUDE_BRIDGE_PROVIDERS_DIR=(Join-Path $root 'providers')
    GEMINI_BRIDGE_IMAGE_DIR=(Join-Path $root 'images'); GEMINI_BRIDGE_PROXY='http://127.0.0.1:1080'
    GEMINI_API_KEY=$key; RUST_LOG='claude_bridge=info'
}
foreach ($entry in (Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\ClaudeCodeBridge').Environment) {
    $pair=$entry -split '=',2
    if ($pair[0] -eq 'GEMINI_BRIDGE_API_KEY_PROFILE') { $envMap[$pair[0]]=$pair[1] }
}
if (Get-NetTCPConnection -LocalPort 18798 -State Listen -ErrorAction SilentlyContinue) { throw 'Isolated test port already in use' }
$process=Start-Process -FilePath 'C:\Program Files\ClaudeCodeBridge\claude-bridge.exe' -WorkingDirectory $root -Environment $envMap -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $root 'stdout.log') -RedirectStandardError (Join-Path $root 'stderr.log')
@{pid=$process.Id;started=[DateTime]::UtcNow.ToString('o')} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'process.json')
$headers=@{Authorization='Bearer '+$token}
try {
    $ready=$false
    for($i=0;$i -lt 30;$i++) {
        try { $status=Invoke-RestMethod 'http://127.0.0.1:18798/admin/status' -Headers $headers -TimeoutSec 2; $ready=$true; break }
        catch { if ($process.HasExited) { throw 'Isolated process exited during startup; inspect stderr.log' }; Start-Sleep -Milliseconds 200 }
    }
    if (!$ready) { throw 'Isolated process did not become ready' }
    $tools=@(@{name='read_marker';description='Return the test marker from the client.';input_schema=@{type='object';properties=@{};additionalProperties=$false}})
    $initial=@{role='user';content='Call read_marker once. When I provide its result, reply with that marker only.'}
    $body=@{model='gemini-4-hydrogen';max_tokens=4096;messages=@($initial);tools=$tools;tool_choice=@{type='tool';name='read_marker'}}
    $first=Invoke-RestMethod 'http://127.0.0.1:18798/v1/messages' -Method Post -Headers $headers -ContentType 'application/json' -Body ($body | ConvertTo-Json -Depth 20) -TimeoutSec 90
    $calls=@($first.content | Where-Object type -eq 'tool_use')
    $signed=@($first.content | Where-Object { $_.type -eq 'thinking' -and $_.signature })
    if ($calls.Count -ne 1 -or $signed.Count -lt 1) { throw 'Expected one tool call and an original thought signature' }
    $body.messages=@($initial,@{role='assistant';content=$first.content},@{role='user';content=@(@{type='tool_result';tool_use_id=$calls[0].id;content='STATELESS_OK_73'})})
    $body.tool_choice=@{type='none'}
    $second=Invoke-WebRequest 'http://127.0.0.1:18798/v1/messages' -Method Post -Headers $headers -ContentType 'application/json' -Body ($body | ConvertTo-Json -Depth 30) -TimeoutSec 90
    $answer=$second.Content | ConvertFrom-Json
    $text=($answer.content | Where-Object type -eq 'text' | ForEach-Object text) -join ''
    $warnings=@($second.Headers['x-claude-bridge-warning'])
    $evidence=@{test='Installed binary, isolated store=false real Google tool roundtrip';model='gemini-4-hydrogen';http_status=[int]$second.StatusCode;tool_calls=$calls.Count;signed_thoughts=$signed.Count;answer=$text;warnings=$warnings;stop_reason=$answer.stop_reason}
    $evidence | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'live-stateless.json') -Encoding utf8
    $evidence | ConvertTo-Json -Depth 8
    if ($text.Trim() -ne 'STATELESS_OK_73' -or ($warnings -join ' ') -match 'textual|cannot be restored') { throw 'Native stateless acceptance failed' }
} finally {
    try { $null=Invoke-RestMethod 'http://127.0.0.1:18798/admin/shutdown' -Method Post -Headers $headers -TimeoutSec 5 } catch { }
    if (!$process.WaitForExit(10000)) { Stop-Process -Id $process.Id; $process.WaitForExit() }
    Write-Output ('ISOLATED_EXIT='+$process.ExitCode)
}
