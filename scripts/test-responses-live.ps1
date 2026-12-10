param(
    [string]$BaseUrl = 'http://127.0.0.1:18787',
    [string]$TokenFile = 'C:\ProgramData\ClaudeCodeBridge\local-auth-token',
    [Parameter(Mandatory)][string]$EvidencePath,
    [switch]$ExerciseConfiguration
)

$ErrorActionPreference = 'Stop'
$token = [IO.File]::ReadAllText($TokenFile).Trim()
$headers = @{ Authorization = "Bearer $token" }
$evidence = [Collections.Generic.List[object]]::new()
$session = 'bridge-live-check-' + [guid]::NewGuid().ToString('N')
$originalEffort = $null
$profileFile = $null

function Invoke-Probe([string]$Path, [object]$Payload, [string]$Label) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $body = $Payload | ConvertTo-Json -Depth 60 -Compress
    $reply = Invoke-WebRequest -Uri ($BaseUrl + $Path) -Method Post -Headers $headers `
        -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body)) `
        -NoProxy -TimeoutSec 120 -SkipHttpErrorCheck
    $entry = [ordered]@{
        label = $Label; status = [int]$reply.StatusCode; seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        continuation = ($reply.Headers['x-claude-bridge-reasoning'] -join ',')
        replayed_reasoning_items = ($reply.Headers['x-claude-bridge-replayed-reasoning-items'] -join ',')
    }
    $evidence.Add($entry)
    if ([int]$reply.StatusCode -ne 200) {
        $errorBody = $reply.Content | ConvertFrom-Json -AsHashtable
        $entry.error = $errorBody.error.message
        throw "$Label returned HTTP $($reply.StatusCode): $($entry.error)"
    }
    if ($Payload.stream) {
        $blocks = @{}
        $stop = $null
        foreach ($line in ($reply.Content -split '\r?\n')) {
            if (-not $line.StartsWith('data:')) { continue }
            $data = $line.Substring(5).Trim()
            if (-not $data -or $data -eq '[DONE]') { continue }
            $event = $data | ConvertFrom-Json -AsHashtable
            switch ($event.type) {
                'content_block_start' { $blocks[[int]$event.index] = $event.content_block; if ($event.content_block.type -eq 'tool_use') { $blocks[[int]$event.index]._arguments = '' } }
                'content_block_delta' {
                    $block = $blocks[[int]$event.index]
                    if ($event.delta.type -eq 'text_delta') { $block.text += $event.delta.text }
                    if ($event.delta.type -eq 'input_json_delta') { $block._arguments += $event.delta.partial_json }
                }
                'message_delta' { $stop = $event.delta.stop_reason }
                'error' { throw "SSE error: $($event.error.message)" }
            }
        }
        if (-not $stop) { throw 'SSE ended without a terminal message_delta' }
        $content = @($blocks.Keys | Sort-Object | ForEach-Object {
            $block = $blocks[$_]
            if ($block.type -eq 'tool_use') { $block.input = $block._arguments | ConvertFrom-Json -AsHashtable; $block.Remove('_arguments') }
            $block
        })
        $message = @{content=$content;stop_reason=$stop}
    } else {
        $message = $reply.Content | ConvertFrom-Json -AsHashtable
    }
    $entry.stop_reason = $message.stop_reason
    $entry.answer = (@($message.content | Where-Object type -eq 'text' | ForEach-Object text) -join '')
    $entry.tool_names = @($message.content | Where-Object type -eq 'tool_use' | ForEach-Object name)
    Write-Host ($entry | ConvertTo-Json -Depth 8 -Compress)
    return $message
}

try {
    $status = Invoke-RestMethod -Uri ($BaseUrl+'/admin/status') -Headers $headers -NoProxy -TimeoutSec 10
    if ($status.active_profile.transport -ne 'openai-responses') { throw 'The active profile must use openai-responses' }
    $profileFile = $status.active_profile.file
    $originalEffort = $status.active_profile.reasoning_effort
    $evidence.Add(@{label='target';base=$BaseUrl;model=$status.active_profile.model;upstream=$status.active_profile.base_url;effort=$originalEffort})
    $math = @{model='claude-sonnet-4-6';max_tokens=4096;thinking=@{type='adaptive'};
        metadata=@{user_id=(@{session_id=$session} | ConvertTo-Json -Compress)};
        messages=@(@{role='user';content='8+1=? Reply only the number.'})}
    $answer = Invoke-Probe '/v1/messages' $math 'adaptive-json-8-plus-1'
    if ((@($answer.content | Where-Object type -eq 'text' | ForEach-Object text) -join '').Trim() -ne '9') { throw 'Arithmetic result is not 9' }

    foreach ($streaming in @($false,$true)) {
        $label = if ($streaming) {'sse'} else {'json'}
        $tool = @{name='lookup_probe_number';description='Submit the computed candidate and return the test number supplied by the client.';
            input_schema=@{type='object';properties=@{candidate=@{type='integer'}};required=@('candidate');additionalProperties=$false}}
        $request = @{model='claude-sonnet-4-6';max_tokens=4096;stream=$streaming;thinking=@{type='adaptive'};
            system='Follow the user request. Call the supplied tool when instructed. After receiving its result reply with only that number.';
            metadata=@{user_id=(@{session_id=($session+'-'+$label)} | ConvertTo-Json -Compress)};
            tools=@($tool);tool_choice=@{type='auto'};
            messages=@(@{role='user';content='Find the smallest positive integer x such that x mod 97 = 23, x mod 89 = 11, and x mod 83 = 7. Check the congruences internally, then call lookup_probe_number once with candidate=x. After receiving its result, reply with only the number returned by the tool, not x.'})}
        $first = Invoke-Probe '/v1/messages' $request ($label+'-tool-call')
        $calls = @($first.content | Where-Object type -eq 'tool_use')
        if ($calls.Count -ne 1 -or $calls[0].name -ne 'lookup_probe_number') { throw 'Expected exactly one probe tool call' }
        if ($calls[0].input.candidate -ne 401312) { throw 'The model submitted an incorrect candidate' }
        $request.messages += @{role='assistant';content=@($first.content)}
        $request.messages += @{role='user';content=@(@{type='tool_result';tool_use_id=$calls[0].id;content='37'})}
        $request.tool_choice = @{type='none'}
        if ($ExerciseConfiguration -and $streaming) {
            $newEffort = if ($originalEffort -eq 'medium') {'high'} else {'medium'}
            Invoke-RestMethod -Uri ($BaseUrl+'/admin/profiles/reasoning-effort') -Headers $headers -Method Post -ContentType 'application/json' `
                -Body (@{file=$profileFile;effort=$newEffort} | ConvertTo-Json -Compress) -NoProxy -TimeoutSec 10 | Out-Null
            $request.system += ' This is an appended instruction update; continue to return only the number.'
            $request.tools += @{name='unused_probe_tool';description='A newly available test tool. Do not call it.';input_schema=@{type='object';properties=@{};additionalProperties=$false}}
        }
        $second = Invoke-Probe '/v1/messages' $request ($label+'-tool-result-replay')
        $latest = $evidence[$evidence.Count-1]
        if ($latest.continuation -ne 'replayed') { throw "Reasoning continuation was not replayed: $($latest.continuation)" }
        if (-not $latest.replayed_reasoning_items -or [int]$latest.replayed_reasoning_items -lt 1) { throw 'No reasoning items were replayed' }
        if ((@($second.content | Where-Object type -eq 'text' | ForEach-Object text) -join '').Trim() -ne '37') { throw 'Tool result answer is not 37' }
    }
} finally {
    if ($ExerciseConfiguration -and $profileFile -and $originalEffort) {
        Invoke-RestMethod -Uri ($BaseUrl+'/admin/profiles/reasoning-effort') -Headers $headers -Method Post -ContentType 'application/json' `
            -Body (@{file=$profileFile;effort=$originalEffort} | ConvertTo-Json -Compress) -NoProxy -TimeoutSec 10 | Out-Null
    }
    [IO.File]::WriteAllText($EvidencePath, ($evidence | ConvertTo-Json -Depth 12), [Text.UTF8Encoding]::new($false))
}
