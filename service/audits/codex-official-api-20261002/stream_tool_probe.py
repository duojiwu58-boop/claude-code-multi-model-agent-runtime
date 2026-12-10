import json, urllib.request, urllib.error
from pathlib import Path
root=Path(__file__).resolve().parents[3]
token=(root/'service/local-auth-token').read_text().strip()
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}));records=[]
def call(name,path,request):
    req=urllib.request.Request('http://127.0.0.1:18787'+path,data=json.dumps(request).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
    with opener.open(req,timeout=120) as response:
        events=[]
        for line in response:
            line=line.decode().strip()
            if line.startswith('data: '):events.append(line[6:] if line[6:]=='[DONE]' else json.loads(line[6:]))
    records.append({'name':name,'request':request,'events':events})
    (Path(__file__).parent/'production-stream-tools.json').write_text(json.dumps(records,ensure_ascii=False,indent=2),encoding='utf-8')
    return events
def final(events):
    assert events[-1]['type']=='response.completed',events[-1]
    assert [e['sequence_number'] for e in events]==list(range(len(events)))
    return events[-1]['response']
tool={'type':'function','name':'read_marker','description':'Read the unknown verification marker','parameters':{'type':'object','properties':{}}}
p={'model':'gpt-6.1-sol','input':'Call read_marker once, then reply exactly with the marker it returns.','tools':[tool],'stream':True,'reasoning':{'summary':'detailed'}}
events=call('responses_stream_function','/v1/responses',p);first=final(events)
fc=next(i for i in first['output'] if i['type']=='function_call')
assert any(e['type']=='response.function_call_arguments.delta' for e in events)
assert next(e['item'] for e in events if e['type']=='response.output_item.done' and e['item']['type']=='function_call')==fc
p={**p,'previous_response_id':first['id'],'input':[{'type':'function_call_output','call_id':fc['call_id'],'output':'SSE_TOOL_829'}]}
second=final(call('responses_stream_result','/v1/responses',p));assert ''.join(part.get('text','') for item in second['output'] if item['type']=='message' for part in item['content'])=='SSE_TOOL_829'
chat_tool={'type':'function','function':{k:v for k,v in tool.items() if k!='type'}}
messages=[{'role':'user','content':'Call read_marker once, then reply exactly with the marker it returns.'}]
p={'model':'gpt-6.1-sol','messages':messages,'tools':[chat_tool],'stream':True,'stream_options':{'include_usage':True}}
events=call('chat_stream_function','/v1/chat/completions',p);assert events[-1]=='[DONE]'
calls={}
for e in events[:-1]:
    for c in e.get('choices',[]):
        for t in c['delta'].get('tool_calls',[]):
            call_item=calls.setdefault(t['index'],{'id':'','type':'function','function':{'name':'','arguments':''}})
            if 'id' in t:call_item['id']=t['id']
            for key in ('name','arguments'):call_item['function'][key]+=t.get('function',{}).get(key,'')
assert len(calls)==1;fc=calls[0];json.loads(fc['function']['arguments'])
messages=messages+[{'role':'assistant','content':None,'tool_calls':[fc]},{'role':'tool','tool_call_id':fc['id'],'content':'CHAT_TOOL_471'}]
p={**p,'messages':messages};events=call('chat_stream_result','/v1/chat/completions',p);assert events[-1]=='[DONE]'
assert ''.join(c['delta'].get('content','') or '' for e in events[:-1] for c in e.get('choices',[]))=='CHAT_TOOL_471'
assert any(e.get('usage',{}).get('total_tokens',0)>0 for e in events[:-1] if isinstance(e.get('usage'),dict))
print(json.dumps({'passed':4,'total':4,'responses_reasoning_summary_requested':'detailed','responses_function_id':first['id'],'chat_function_call_id':fc['id']}))
