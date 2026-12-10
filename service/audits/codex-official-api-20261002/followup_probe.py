import json, time, urllib.request, urllib.error
from pathlib import Path
here = Path(__file__).resolve().parent
token = (here.parents[2] / 'service/local-auth-token').read_text().strip()
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
model = 'gpt-6.1-sol'
cases = [
    ('responses_json_object_repeat', '/v1/responses', {'model': model, 'store': False, 'input': 'Return a JSON object with status equal to OK.', 'text': {'format': {'type': 'json_object'}}}),
    ('chat_json_object', '/v1/chat/completions', {'model': model, 'messages': [{'role': 'user', 'content': 'Return a JSON object with status equal to OK.'}], 'response_format': {'type': 'json_object'}}),
    ('reasoning_summary_actual', '/v1/responses', {'model': model, 'store': False, 'input': 'Find the smallest positive integer n for which n mod 7 is 3, n mod 11 is 5, and n mod 13 is 7. Verify all three. Return a short final answer.', 'reasoning': {'summary': 'detailed'}}),
    ('strict_basic', '/v1/responses', {'model': model, 'store': False, 'input': 'Reply exactly STRICT_OK', 'bridge_controls': {'mode': 'strict'}}),
]
records=[]
for name,path,body in cases:
    start=time.monotonic()
    req=urllib.request.Request('http://127.0.0.1:18787'+path,data=json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
    r={'name':name,'path':path,'request':body}
    try:
        try: response=opener.open(req,timeout=120)
        except urllib.error.HTTPError as e: response=e
        with response:
            r.update(http=response.status,body=json.loads(response.read()),headers=[(k,v) for k,v in response.headers.items() if k.lower().startswith('x-')])
    except Exception as e:r['exception']=str(e)
    r['seconds']=round(time.monotonic()-start,3)
    records.append(r)
    (here/'followup-results.json').write_text(json.dumps(records,ensure_ascii=False,indent=2),encoding='utf-8')
    print(json.dumps(r,ensure_ascii=False),flush=True)
