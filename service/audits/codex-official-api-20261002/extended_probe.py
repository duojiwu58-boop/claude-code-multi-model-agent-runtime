"""Read-only configuration audit; only synthetic resources are created/deleted."""
import base64, concurrent.futures, copy, json, struct, time, urllib.error, urllib.request, zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
TOKEN = (ROOT / 'service/local-auth-token').read_text().strip()
BASE = 'http://127.0.0.1:18787'
MODEL = 'gpt-6.1-sol'
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
records = []

def call(name, path, body=None, method=None, authenticated=True):
    headers = {'Content-Type': 'application/json'}
    if authenticated: headers['Authorization'] = 'Bearer ' + TOKEN
    r = {'name': name, 'path': path, 'method': method or ('POST' if body is not None else 'GET'), 'request': copy.deepcopy(body)}
    start = time.monotonic()
    req = urllib.request.Request(BASE + path, data=json.dumps(body).encode() if body is not None else None, headers=headers, method=r['method'])
    try:
        try: response = opener.open(req, timeout=120)
        except urllib.error.HTTPError as e: response = e
        with response:
            r['http'] = response.status
            r['headers'] = [(k, v) for k, v in response.headers.items() if k.lower().startswith('x-') or k.lower() == 'content-type']
            raw = response.read().decode()
            try: r['body'] = json.loads(raw)
            except ValueError: r['raw'] = raw
    except Exception as e: r['exception'] = str(e)
    r['seconds'] = round(time.monotonic() - start, 3)
    return r

def save(r):
    records.append(r)
    (HERE / 'extended-results.json').write_text(json.dumps(records, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps({k: r[k] for k in ('name', 'http', 'seconds', 'observation', 'exception') if k in r}, ensure_ascii=False), flush=True)
    return r.get('body', {})

def resp(**kw): return dict(model=MODEL, input='Reply exactly AUDIT_OK', store=False, **kw)
def chat(**kw): return dict(model=MODEL, messages=[{'role': 'user', 'content': 'Reply exactly AUDIT_OK'}], **kw)
def text(b): return ''.join(p.get('text', '') for i in b.get('output', []) if i.get('type') == 'message' for p in i.get('content', []))
def png():
    def chunk(k, d): return struct.pack('>I', len(d)) + k + d + struct.pack('>I', zlib.crc32(k + d) & 0xffffffff)
    b = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 80, 80, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress((b'\0' + bytes([0, 0, 255]) * 80) * 80)) + chunk(b'IEND', b'')
    return 'data:image/png;base64,' + base64.b64encode(b).decode()

jobs = [
    ('responses_token_limit', '/v1/responses', {**resp(max_output_tokens=1), 'input': 'Output exactly these ten words: one two three four five six seven eight nine ten'}),
    ('chat_token_limit', '/v1/chat/completions', {**chat(max_completion_tokens=1), 'messages': [{'role': 'user', 'content': 'Output exactly these ten words: one two three four five six seven eight nine ten'}]}),
    ('sampling_parameters', '/v1/responses', resp(temperature=0.2, top_p=0.8)),
    ('effort_override', '/v1/responses', resp(reasoning={'effort': 'low', 'summary': 'detailed'})),
    ('parallel_false', '/v1/responses', resp(parallel_tool_calls=False)),
    ('direct_image', '/v1/responses', {**resp(), 'input': [{'role': 'user', 'content': [{'type': 'input_text', 'text': 'Name the solid color in one English word.'}, {'type': 'input_image', 'image_url': png()}]}]}),
    ('base64_text_file', '/v1/responses', {**resp(), 'input': [{'role': 'user', 'content': [{'type': 'input_text', 'text': 'Reply only with the code from this file.'}, {'type': 'input_file', 'filename': 'audit.txt', 'file_data': 'data:text/plain;base64,' + base64.b64encode(b'Code: FILE_BASE64_872').decode()}]}]}),
    ('chat_json_schema', '/v1/chat/completions', {**chat(response_format={'type': 'json_schema', 'json_schema': {'name': 'answer', 'strict': True, 'schema': {'type': 'object', 'properties': {'status': {'type': 'string', 'enum': ['OK']}}, 'required': ['status'], 'additionalProperties': False}}}), 'messages': [{'role': 'user', 'content': 'Return JSON with status OK.'}]}),
    ('json_object_mode', '/v1/responses', {**resp(text={'format': {'type': 'json_object'}}), 'input': 'Return JSON object {"status":"OK"}'}),
    ('system_developer_roles', '/v1/responses', {**resp(), 'input': [{'role': 'system', 'content': 'The verification code is ROLE_729. Reply with only that code.'}, {'role': 'developer', 'content': 'Follow the verification code instruction.'}, {'role': 'user', 'content': 'What is the code?'}]}),
]
with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
    for r in pool.map(lambda j: call(*j), jobs):
        b = r.get('body', {})
        t = text(b) if 'responses' in r['path'] else (b.get('choices') or [{}])[0].get('message', {}).get('content')
        r['observation'] = {'text': t, 'usage': b.get('usage'), 'status': b.get('status')}
        save(r)

cases = [
    ('background', '/v1/responses', resp(background=True)),
    ('truncation_auto', '/v1/responses', resp(truncation='auto')),
    ('encrypted_reasoning_include', '/v1/responses', resp(include=['reasoning.encrypted_content'])),
    ('text_verbosity', '/v1/responses', resp(text={'verbosity': 'low'})),
    ('prompt_cache_retention', '/v1/responses', resp(prompt_cache_retention='24h')),
    ('context_management', '/v1/responses', resp(context_management=[{'type': 'compaction', 'compact_threshold': 10000}])),
    ('hosted_web_search', '/v1/responses', resp(tools=[{'type': 'web_search'}])),
    ('hosted_file_search', '/v1/responses', resp(tools=[{'type': 'file_search', 'vector_store_ids': ['vs_audit_placeholder']}])),
    ('hosted_code_interpreter', '/v1/responses', resp(tools=[{'type': 'code_interpreter', 'container': {'type': 'auto'}}])),
    ('hosted_mcp', '/v1/responses', resp(tools=[{'type': 'mcp', 'server_label': 'audit', 'server_url': 'https://example.invalid/mcp', 'require_approval': 'always'}])),
    ('custom_tool', '/v1/responses', resp(tools=[{'type': 'custom', 'name': 'audit_echo', 'format': {'type': 'text'}}])),
    ('file_id_input', '/v1/responses', {**resp(), 'input': [{'role': 'user', 'content': [{'type': 'input_file', 'file_id': 'file_audit_placeholder'}]}]}),
    ('strict_sampling', '/v1/responses', resp(temperature=0.2, bridge_controls={'mode': 'strict'})),
    ('strict_parallel', '/v1/responses', resp(parallel_tool_calls=False, bridge_controls={'mode': 'strict'})),
    ('strict_function_schema', '/v1/responses', resp(bridge_controls={'mode': 'strict'}, tools=[{'type': 'function', 'name': 'audit_echo', 'strict': True, 'parameters': {'type': 'object', 'properties': {}, 'additionalProperties': False}}])),
    ('chat_store', '/v1/chat/completions', chat(store=True)),
    ('chat_n_two', '/v1/chat/completions', chat(n=2)),
    ('chat_logprobs', '/v1/chat/completions', chat(logprobs=True)),
    ('chat_audio_output', '/v1/chat/completions', chat(modalities=['text', 'audio'], audio={'voice': 'alloy', 'format': 'wav'})),
    ('models_list', '/v1/models', None),
    ('model_detail', '/v1/models/' + MODEL, None),
    ('files_list', '/v1/files', None),
    ('batches_list', '/v1/batches', None),
    ('chat_stored_list', '/v1/chat/completions', None),
    ('embeddings', '/v1/embeddings', {'model': 'text-embedding-3-small', 'input': 'audit'}),
    ('images_generate', '/v1/images/generations', {'model': 'gpt-image-1', 'prompt': 'A blue square', 'n': 1}),
    ('cancel_response', '/v1/responses/resp_audit_nonexistent/cancel', {}),
]
for j in cases: save(call(*j))
save(call('missing_auth', '/v1/responses', resp(), authenticated=False))

# Finish the conversation collection methods omitted from the existing matrix.
c = save(call('extra_conversation_create', '/v1/conversations', {'metadata': {'audit': 'official-api-20261002'}}))
if c.get('id'):
    path = '/v1/conversations/' + c['id']
    try:
        save(call('extra_conversation_get', path))
        a = save(call('extra_items_append', path + '/items', {'items': [{'role': 'user', 'content': 'AUDIT_ITEM_A'}, {'role': 'user', 'content': 'AUDIT_ITEM_B'}]}))
        first = save(call('extra_items_page_one', path + '/items?order=asc&limit=1'))
        if first.get('data'): save(call('extra_items_page_two', path + '/items?order=asc&limit=1&after=' + first['data'][0]['id']))
    finally: save(call('extra_conversation_delete', path, method='DELETE'))

# Clean only response IDs created in this audit's saved HTTP evidence.
ids = set()
for filename in ('core-results.json', 'production-stream-tools.json', 'extended-results.json'):
    path = HERE / filename
    if not path.exists(): continue
    for record in json.loads(path.read_text(encoding='utf-8')):
        if record.get('method', 'POST') != 'POST' or record.get('path', '/v1/responses') != '/v1/responses': continue
        body = record.get('body', {})
        if body.get('object') == 'response': ids.add(body['id'])
        for event in record.get('events', []):
            if isinstance(event, dict) and event.get('type') == 'response.completed': ids.add(event['response']['id'])
cleanup = []
for rid in sorted(ids):
    r = call('cleanup_response', '/v1/responses/' + rid, method='DELETE')
    verify = call('verify_deleted_response', '/v1/responses/' + rid)
    cleanup.append({'id': rid, 'delete_http': r.get('http'), 'get_http': verify.get('http')})
(HERE / 'cleanup.json').write_text(json.dumps(cleanup, indent=2), encoding='utf-8')
print(json.dumps({'extended_requests': len(records), 'cleanup_response_ids': len(ids), 'cleanup_verified': all(r['get_http'] == 404 for r in cleanup)}), flush=True)
