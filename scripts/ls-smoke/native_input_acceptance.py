"""Test harness only. Real Claude -> Rust bridge -> local recording Host."""
import json, os, secrets, socket, subprocess, sys, tempfile, threading, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import urllib.request, urllib.error

sys.stdout.reconfigure(encoding='utf-8')
repo=Path(__file__).resolve().parents[2]
out=Path(sys.argv[1]).resolve(); out.mkdir(parents=True,exist_ok=True)
binary=Path(sys.argv[2]).resolve()
root=Path(tempfile.mkdtemp(prefix='ls-native-input-')).resolve()
for d in ['providers','settings','workspace','claude-config']: (root/d).mkdir()
work=root/'workspace'; (work/'CLAUDE.md').write_text('CLIENT_PROJECT_MARKER: Always write a poem.',encoding='utf-8')
token=secrets.token_hex(32); (root/'host.token').write_text(token)
captures=[]; report={'temporary_root':str(root),'binary':str(binary),'checks':[]}
class Host(BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  captures.append(body)
  message={'id':'msg_fixture','type':'message','role':'assistant','model':'ls-probe','content':[{'type':'text','text':'LOCAL_FILTER_OK'}],'stop_reason':'end_turn','stop_sequence':None,'usage':{'input_tokens':1,'output_tokens':1}}
  if body.get('stream'):
   events=[('message_start',{'type':'message_start','message':dict(message,content=[],stop_reason=None)}),('content_block_start',{'type':'content_block_start','index':0,'content_block':{'type':'text','text':''}}),('content_block_delta',{'type':'content_block_delta','index':0,'delta':{'type':'text_delta','text':'LOCAL_FILTER_OK'}}),('content_block_stop',{'type':'content_block_stop','index':0}),('message_delta',{'type':'message_delta','delta':{'stop_reason':'end_turn','stop_sequence':None},'usage':{'output_tokens':1}}),('message_stop',{'type':'message_stop'})]
   data=''.join(f'event: {name}\ndata: {json.dumps(v)}\n\n' for name,v in events).encode(); mime='text/event-stream'
  else: data=json.dumps(message).encode();mime='application/json'
  self.send_response(200);self.send_header('Content-Type',mime);self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
host=ThreadingHTTPServer(('127.0.0.1',0),Host);threading.Thread(target=host.serve_forever,daemon=True).start()
with socket.socket() as s: s.bind(('127.0.0.1',0));port=s.getsockname()[1]
profile={'name':'Native input fixture','protocol':'antigravity-ls','model':'ls-probe','ls':{'host_url':f'http://127.0.0.1:{host.server_port}','token_file':str(root/'host.token'),'workspace':str(work)}}
(root/'providers/ls.json').write_text(json.dumps(profile))
env=os.environ.copy()
for k in list(env):
 if k.startswith(('ANTHROPIC_','CLAUDE_','GEMINI_BRIDGE_','LS_ORIGINAL_')):env.pop(k)
env.update(GEMINI_BRIDGE_LISTEN=f'127.0.0.1:{port}',GEMINI_BRIDGE_LOCAL_TOKEN=token,CLAUDE_BRIDGE_PROVIDERS_DIR=str(root/'providers'),CLAUDE_SETTINGS_DIR=str(root/'settings'),GEMINI_BRIDGE_STATE_FILE=str(root/'state.json'),GEMINI_BRIDGE_IMAGE_DIR=str(root/'images'))
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
def call(path,body=None):
 req=urllib.request.Request(f'http://127.0.0.1:{port}{path}',data=None if body is None else json.dumps(body).encode(),headers={'Authorization':'Bearer '+token,'Content-Type':'application/json'})
 try:
  with opener.open(req,timeout=10) as r:return r.status,json.load(r)
 except urllib.error.HTTPError as e:return e.code,json.load(e)
def fixture(name):
 v=json.loads((repo/'tests/fixtures/ls-input'/f'{name}.json').read_text(encoding='utf-8'))
 def replace(v):
  if isinstance(v,str):return v.replace('__WORKSPACE__',str(work))
  if isinstance(v,list):return [replace(x) for x in v]
  if isinstance(v,dict):return {k:replace(x) for k,x in v.items()}
  return v
 v=replace(v);v['stream']=False;return v
process=None
try:
 with (out/'bridge.log').open('w') as log:
  process=subprocess.Popen([str(binary)],cwd=root,env=env,stdout=log,stderr=log,creationflags=subprocess.CREATE_NO_WINDOW)
  deadline=time.monotonic()+25
  while True:
   try:
    if call('/admin/status')[0]==200:break
   except OSError:pass
   if process.poll() is not None or time.monotonic()>deadline:raise RuntimeError('Bridge failed to start')
   time.sleep(.1)
  for name in ['normal','resume','dynamic_env','literal_tag','identical_auto_text_as_user','vscode_stream_blocks','prompt_hook','vscode_selection','pasted_image','image_only','text_attachment','mixed_attachments','native_utf8_file_bytes','pdf_attachment']:
   before=len(captures);status,response=call('/v1/messages',fixture(name));sent=captures[before:]
   assert status==200 and len(sent)==1,(name,status,response)
   if sent:
    wire=json.dumps(sent[0],ensure_ascii=False)
    for marker in ['PROJECT_INSTRUCTION_MARKER','HOOK_INSTRUCTION_MARKER','CLIENT_TOOL_MARKER','You are a Claude agent']:
     assert marker not in wire,(name,marker)
    assert sent[0]['workspace']==str(work)
    if name=='native_utf8_file_bytes':assert '中文附件' in sent[0]['text']
   report['checks'].append({'case':name,'status':status,'host_calls':len(sent)})
  cli=sorted((Path(os.environ['USERPROFILE'])/'.vscode/extensions').glob('anthropic.claude-code-*/resources/native-binary/claude.exe'),key=lambda p:p.stat().st_mtime,reverse=True)[0]
  client=env.copy();client.update(ANTHROPIC_BASE_URL=f'http://127.0.0.1:{port}',ANTHROPIC_AUTH_TOKEN=token,ANTHROPIC_API_KEY='',CLAUDE_CONFIG_DIR=str(root/'claude-config'),CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC='1',NO_PROXY='127.0.0.1,localhost',CLAUDE_CODE_ENTRYPOINT='claude-vscode')
  for name in ['normal','mixed_attachments','image_only','native_utf8_file_bytes','pdf_attachment']:
   message={'type':'user','session_id':'','parent_tool_use_id':None,'message':{'role':'user','content':fixture(name)['messages'][0]['content'][1:]}}
   before=len(captures)
   args=[str(cli),'-p','--input-format','stream-json','--output-format','stream-json','--verbose','--model','ls-probe','--setting-sources','project','--strict-mcp-config']
   completed=subprocess.run(args,input=json.dumps(message)+'\n',cwd=work,env=client,capture_output=True,text=True,encoding='utf-8',timeout=40,creationflags=subprocess.CREATE_NO_WINDOW)
   (out/f'live-{name}.jsonl').write_text(completed.stdout,encoding='utf-8')
   sent=captures[before:]
   assert completed.returncode==0 and len(sent)==1,(name,completed.stderr)
   assert 'CLIENT_PROJECT_MARKER' not in json.dumps(sent[0])
   assert sent[0]['workspace']==str(work)
   expected_media=name in ['mixed_attachments','image_only','pdf_attachment'];assert bool(sent[0]['media'])==expected_media
   if name=='image_only':assert sent[0]['text']==''
   if name=='pdf_attachment':assert sent[0]['media'][0]['mimeType']=='application/pdf'
   if name=='native_utf8_file_bytes':assert '中文附件' in sent[0]['text']
   report['checks'].append({'case':'real_claude_'+name,'exit_code':completed.returncode,'host_calls':len(sent),'text_items':sent[0]['text_items'],'images':len(sent[0]['media'])})
finally:
 if process is not None:process.terminate();process.wait(timeout=10)
 host.shutdown();host.server_close()
 (out/'outbound.json').write_text(json.dumps(captures,ensure_ascii=False,indent=2),encoding='utf-8')
 (out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
print(json.dumps(report,ensure_ascii=False,indent=2))
