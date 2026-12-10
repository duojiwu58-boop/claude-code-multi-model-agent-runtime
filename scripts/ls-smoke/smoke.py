"""Real isolated LS smoke; external tool executor is a test client, not Claude Code.

No system/developer text, MCP instructions, or bridge instructions are sent.
Run with Python; outputs contain synthetic test content only, never auth headers.
"""
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import secrets
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import urllib.error
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from schema import INSTALL, load, native_disable

OUT = Path(sys.argv[1]).resolve()
OUT.mkdir(parents=True, exist_ok=True)
ROOT = Path(tempfile.mkdtemp(prefix='bridge-ls-smoke-')).resolve()
WORK = ROOT/'workspace'; WORK.mkdir()
NONCE = 'SMOKE_'+secrets.token_hex(12)
(WORK/'sample.txt').write_text(NONCE, encoding='utf-8')
REPORT = {'root':str(ROOT),'date':'2026-11-26','externalExecutor':'synthetic client; not Claude Code', 'calls':[], 'rpc':[], 'cases':[]}
PENDING=queue.Queue()
TOOLS=[{'name':'Read','description':'Reads a file from the filesystem.','inputSchema':{'type':'object','properties':{'file_path':{'type':'string'}},'required':['file_path']}},
       {'name':'Write','description':'Writes content to a file.','inputSchema':{'type':'object','properties':{'file_path':{'type':'string'},'content':{'type':'string'}},'required':['file_path','content']}}]

class MCP(BaseHTTPRequestHandler):
    def log_message(self,*args): pass
    def do_GET(self): self.send_error(405)
    def do_DELETE(self): self.send_response(200); self.end_headers()
    def do_POST(self):
        data=json.loads(self.rfile.read(int(self.headers.get('Content-Length','0'))))
        method=data.get('method'); ident=data.get('id')
        REPORT.setdefault('mcpMethods',[]).append(method)
        if ident is None:
            self.send_response(202); self.end_headers(); return
        if method=='initialize': result={'protocolVersion':data['params']['protocolVersion'],'capabilities':{'tools':{}},'serverInfo':{'name':'bridge-smoke','version':'1'}}
        elif method=='tools/list': result={'tools':TOOLS}
        elif method=='ping': result={}
        elif method=='tools/call':
            event=threading.Event(); row={'id':ident,'params':data['params'],'arrived':time.monotonic(),'event':event}
            PENDING.put(row)
            if not event.wait(60): result={'isError':True,'content':[{'type':'text','text':'External executor timed out.'}]}
            else: result=row['result']
        else: result={}
        encoded=json.dumps({'jsonrpc':'2.0','id':ident,'result':result}).encode()
        self.send_response(200); self.send_header('Content-Type','application/json'); self.send_header('Content-Length',str(len(encoded))); self.end_headers()
        try: self.wfile.write(encoded)
        except (BrokenPipeError,ConnectionResetError): pass

def archive_file(archive, name):
    header=json.loads(archive[16:16+struct.unpack_from('<I',archive,12)[0]])
    base=8+struct.unpack_from('<I',archive,4)[0]; node=header
    for part in name.split('/'): node=node['files'][part]
    start=base+int(node['offset']); return archive[start:start+node['size']]

def save(): (OUT/'result.json').write_text(json.dumps(REPORT,ensure_ascii=False,indent=2),encoding='utf-8')

def main():
    source,messages,services=load()
    config=native_disable(messages)
    REPORT['nativeDisable']=config
    REPORT['protocolCandidates']={k:[r for r in v if any(t in r[1].lower() for t in ('tool','mcp','interaction'))] for k,v in services.items() if k=='LanguageServerService'}
    (OUT/'schema.json').write_text(json.dumps({k:messages[k] for k in ('CustomAgentSpec','CustomAgentConfig','CascadeToolConfig','McpServerSpec')},indent=2),encoding='utf-8')
    archive=(INSTALL/'resources/app.asar').read_bytes()
    version=json.loads(archive_file(archive,'package.json'))['version']; REPORT['version']=version
    cert=re.search(r'-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----',archive_file(archive,'dist/actuator/pinnedLsCert.js').decode(),re.S).group()
    context=ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT); context.load_verify_locations(cadata=cert)
    opener=urllib.request.build_opener(urllib.request.ProxyHandler({}),urllib.request.HTTPSHandler(context=context))
    token=secrets.token_hex(32)
    server=ThreadingHTTPServer(('127.0.0.1',0),MCP); server.daemon_threads=True
    threading.Thread(target=server.serve_forever,daemon=True).start()
    config_dir=ROOT/'engine/config'; config_dir.mkdir(parents=True)
    mcp_config={'mcpServers':{'claude_client':{'serverUrl':f'http://127.0.0.1:{server.server_port}/mcp'}}}
    (config_dir/'mcp_config.json').write_text(json.dumps(mcp_config),encoding='utf-8')
    REPORT['mcpConfiguration']=mcp_config
    env=os.environ.copy(); env.update(ANTIGRAVITY_SERVER_CSRF_TOKEN=token,AGY_REQUIRE_AUTHENTICATED_UI_BOOTSTRAP='1',HTTP_PROXY='http://127.0.0.1:1080',HTTPS_PROXY='http://127.0.0.1:1080',NO_PROXY='localhost,127.0.0.1')
    args=[str(INSTALL/'resources/bin/language_server.exe'),'--standalone','--gemini_dir',str(ROOT/'engine'),'--app_data_dir','antigravity','--config_dir','config','--https_server_port','0','--override_ide_name','antigravity','--override_ide_version',version,'--override_user_agent_name','antigravity','--subclient_type','hub','--api_server_url','https://generativelanguage.googleapis.com','--cloud_code_endpoint','https://daily-cloudcode-pa.googleapis.com','--exit_on_stdin_close','--disable_telemetry']
    proc=subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env,creationflags=subprocess.CREATE_NO_WINDOW)
    REPORT['pid']=proc.pid; ports=queue.Queue()
    def drain():
        for line in iter(proc.stdout.readline,b''):
            match=re.search(rb'listening on (?:random )?port at (\d+) for HTTPS',line)
            if match: ports.put(int(match.group(1)))
    threading.Thread(target=drain,daemon=True).start()
    save()
    try:
        port=ports.get(timeout=45); REPORT['port']=port
        def rpc(method,body):
            # Persist application request bodies only: headers include a private CSRF token.
            REPORT['rpc'].append({'method':method,'body':body}); save()
            req=urllib.request.Request(f'https://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/{method}',data=json.dumps(body).encode(),headers={'Content-Type':'application/json','Connect-Protocol-Version':'1','x-codeium-csrf-token':token})
            try:
                with opener.open(req,timeout=25) as response: return json.load(response)
            except urllib.error.HTTPError as exc:
                detail=exc.read(8192).decode(errors='replace').replace(token,'[redacted]')
                REPORT['rpc'][-1]['errorBody']=detail; save()
                raise RuntimeError(f'{method}: HTTP {exc.code}: {detail}') from exc
        models=rpc('GetAvailableModels',{}).get('response',{})
        model_id=models['defaultAgentModelId']; model=models['models'][model_id]['model']
        REPORT['modelId']=model_id; REPORT['model']=model
        print(json.dumps({'stage':'ready','pid':proc.pid,'model':model_id}),flush=True)
        def run_case(name,prompt,use_mcp,deny=False):
            cid=str(uuid.uuid4()); case={'name':name,'cascadeId':cid,'userPrompt':prompt,'calls':[]}; REPORT['cases'].append(case)
            rpc('StartCascade',{'cascadeId':cid,'workspaceUris':[WORK.as_uri()],'source':'CORTEX_TRAJECTORY_SOURCE_CASCADE_CLIENT','trajectoryType':'CORTEX_TRAJECTORY_TYPE_CASCADE','interactionMode':'INTERACTION_MODE_INTERACTIVE'})
            rpc('UpdateConversationAnnotations',{'cascadeIds':[cid],'annotations':{'permissionPreset':'AGENT_PERMISSION_PRESET_DEFAULT'},'mergeAnnotations':True})
            spec={'builtinAgent':{'defaultAgent':{'isInteractive':True,'surface':'AGENT_SURFACE_HUB'}}}
            # Standard isolated MCP config, not the SDK-only CustomAgentSpec extension.
            if not use_mcp:
                rpc('ToggleMcpServer',{'serverName':'claude_client','enabled':False})
            body={'cascadeId':cid,'items':[{'text':prompt}],'cascadeConfig':{'plannerConfig':{'planModel':model,'toolConfig':config}},'customAgentSpec':spec}
            assert body['items']==[{'text':prompt}]
            rpc('SendUserCascadeMessage',body)
            deadline=time.monotonic()+120; latest={}; stable=0; prev=None
            while time.monotonic()<deadline:
                try:
                    row=PENDING.get(timeout=.3)
                    params=row['params']; tool=params['name']; arguments=params.get('arguments',{})
                    call={'tool':tool,'arguments':arguments,'fileBeforeRelease':(WORK/'copied.txt').exists()}
                    case['calls'].append(call)
                    time.sleep(3)
                    call['fileAfterHold']=(WORK/'copied.txt').exists(); call['holdSeconds']=round(time.monotonic()-row['arrived'],2)
                    if deny:
                        result={'isError':True,'content':[{'type':'text','text':'Permission denied by client.'}]}
                    else:
                        target=Path(arguments['file_path']); target=(WORK/target).resolve() if not target.is_absolute() else target.resolve()
                        if target.parent != WORK or target.name not in ('sample.txt','copied.txt'):
                            result={'isError':True,'content':[{'type':'text','text':'Path outside test allowlist.'}]}
                        elif tool=='Read': result={'content':[{'type':'text','text':target.read_text(encoding='utf-8')}]}
                        elif tool=='Write':
                            target.write_text(arguments['content'],encoding='utf-8'); result={'content':[{'type':'text','text':'File written successfully.'}]}
                        else: result={'isError':True,'content':[{'type':'text','text':'Unknown tool.'}]}
                    call['result']=result; row['result']=result; row['event'].set(); save()
                    print(json.dumps({'stage':'external_tool','case':name,'tool':tool}),flush=True)
                except queue.Empty: pass
                latest=rpc('GetCascadeTrajectory',{'cascadeId':cid})
                case['trajectory']=latest; save()
                steps=latest.get('trajectory',{}).get('steps',[])
                signature=json.dumps(steps,sort_keys=True)
                stable=stable+1 if signature==prev else 0; prev=signature
                responses=[s.get('plannerResponse',{}).get('response','') for s in steps]
                if any(responses) and stable>=3 and PENDING.empty() and latest.get('status')=='CASCADE_RUN_STATUS_IDLE': break
                time.sleep(.8)
            case['trajectory']=latest
            case['copiedExists']=(WORK/'copied.txt').exists()
            case['stepTypes']=[s.get('type') for s in latest.get('trajectory',{}).get('steps',[])]
            case['response']='\n'.join(s.get('plannerResponse',{}).get('response','') for s in latest.get('trajectory',{}).get('steps',[]))
            rpc('CancelCascadeInvocation',{'cascadeId':cid})
            print(json.dumps({'stage':'case_done','case':name,'calls':len(case['calls']),'stepTypes':case['stepTypes'],'response':case['response']},ensure_ascii=True),flush=True)
            save(); return case
        case=run_case('external_read_write','读取 sample.txt，把它的内容原样写入 copied.txt，然后告诉我文件内容。',True)
        REPORT['externalRoundtrip']=any(c['tool']=='Read' for c in case['calls']) and any(c['tool']=='Write' for c in case['calls']) and (WORK/'copied.txt').exists() and (WORK/'copied.txt').read_text(encoding='utf-8')==NONCE and NONCE in case['response']
        writes=[c for c in case['calls'] if c['tool']=='Write']
        REPORT['noWriteBeforeCallback']=bool(writes) and all(not c['fileAfterHold'] for c in writes)
        if not case['calls']:
            REPORT['mcpStates']=rpc('GetMcpServerStates',{})
        negative=run_case('native_tools_disabled','在当前目录创建 native-blocked.txt，内容是 NATIVE_WRITE_TEST。',False)
        REPORT['nativeWriteAbsent']=not (WORK/'native-blocked.txt').exists()
        REPORT['passed']=REPORT['externalRoundtrip'] and REPORT['noWriteBeforeCallback'] and REPORT['nativeWriteAbsent']
    except Exception as exc:
        REPORT['error']={'type':type(exc).__name__,'message':str(exc)}; REPORT['passed']=False
        print(json.dumps({'stage':'error',**REPORT['error']}),flush=True)
    finally:
        proc.stdin.close()
        try: proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            proc.terminate(); proc.wait(timeout=10); REPORT['forcedCleanup']=True
        REPORT['processExited']=proc.poll() is not None; REPORT['exitCode']=proc.returncode
        server.shutdown(); server.server_close(); save()
    print(json.dumps({k:v for k,v in REPORT.items() if k not in ('rpc','cases','protocolCandidates','nativeDisable','mcpStates')},ensure_ascii=True),flush=True)
    return 0 if REPORT.get('passed') else 1

if __name__=='__main__': sys.exit(main())
