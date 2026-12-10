"""Isolated HTTP Messages -> LS agent -> HTTP/SSE feasibility prototype.

LS owns all tools. Only explicit user text becomes LS message text.
This is a smoke adapter, not a production provider or a Claude Code E2E test.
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
import urllib.error
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from schema import INSTALL

def archive_file(archive, name):
    node=json.loads(archive[16:16+struct.unpack_from('<I',archive,12)[0]])
    base=8+struct.unpack_from('<I',archive,4)[0]
    for part in name.split('/'): node=node['files'][part]
    start=base+int(node['offset']); return archive[start:start+node['size']]

class Engine:
    def __init__(self, report, save):
        self.report=report; self.save=save; self.sessions={}; self.proc=None
        self.root=Path(tempfile.mkdtemp(prefix='bridge-ls-agent-')).resolve()
        self.workspace=self.root/'workspace'; self.workspace.mkdir()
        report['root']=str(self.root); report['workspace']=str(self.workspace)
        archive=(INSTALL/'resources/app.asar').read_bytes()
        report['version']=json.loads(archive_file(archive,'package.json'))['version']
        cert=re.search(r'-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----',archive_file(archive,'dist/actuator/pinnedLsCert.js').decode(),re.S).group()
        ctx=ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT); ctx.load_verify_locations(cadata=cert)
        self.opener=urllib.request.build_opener(urllib.request.ProxyHandler({}),urllib.request.HTTPSHandler(context=ctx))
        self.token=secrets.token_hex(32)
        env=os.environ.copy(); env.update(ANTIGRAVITY_SERVER_CSRF_TOKEN=self.token,AGY_REQUIRE_AUTHENTICATED_UI_BOOTSTRAP='1',HTTP_PROXY='http://127.0.0.1:1080',HTTPS_PROXY='http://127.0.0.1:1080',NO_PROXY='localhost,127.0.0.1')
        args=[str(INSTALL/'resources/bin/language_server.exe'),'--standalone','--gemini_dir',str(self.root/'engine'),'--app_data_dir','antigravity','--config_dir','config','--https_server_port','0','--override_ide_name','antigravity','--override_ide_version',report['version'],'--override_user_agent_name','antigravity','--subclient_type','hub','--api_server_url','https://generativelanguage.googleapis.com','--cloud_code_endpoint','https://daily-cloudcode-pa.googleapis.com','--exit_on_stdin_close','--disable_telemetry']
        self.proc=subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env,creationflags=subprocess.CREATE_NO_WINDOW)
        report['pid']=self.proc.pid; ports=queue.Queue()
        def drain():
            for line in iter(self.proc.stdout.readline,b''):
                match=re.search(rb'listening on (?:random )?port at (\d+) for HTTPS',line)
                if match: ports.put(int(match.group(1)))
        threading.Thread(target=drain,daemon=True).start(); self.save()
        try:
            self.port=ports.get(timeout=45)
            models=self.rpc('GetAvailableModels',{}).get('response',{})
            self.model_id=models['defaultAgentModelId']; self.model=models['models'][self.model_id]['model']
            report['modelId']=self.model_id
        except BaseException:
            self.close(); raise

    def rpc(self,method,body):
        if method!='GetCascadeTrajectory': self.report['outbound'].append({'method':method,'body':body}); self.save()
        request=urllib.request.Request(f'https://127.0.0.1:{self.port}/exa.language_server_pb.LanguageServerService/{method}',data=json.dumps(body).encode(),headers={'Content-Type':'application/json','Connect-Protocol-Version':'1','x-codeium-csrf-token':self.token})
        try:
            with self.opener.open(request,timeout=25) as response: return json.load(response)
        except urllib.error.HTTPError as exc:
            raise RuntimeError(f'{method}: HTTP {exc.code}: '+exc.read(2000).decode(errors='replace').replace(self.token,'[redacted]')) from exc

    def request(self,body,emit):
        # Explicit envelope fields only. No role coercion, history summarization,
        # tool schema conversion, or bridge-authored prose.
        sid=body.get('metadata',{}).get('session_id')
        messages=body.get('messages',[])
        if not sid or not messages or messages[-1].get('role')!='user': raise ValueError('Explicit session_id and final user message required')
        content=messages[-1].get('content')
        if isinstance(content,str): texts=[content]
        elif isinstance(content,list) and content and all(x.get('type')=='text' and isinstance(x.get('text'),str) for x in content): texts=[x['text'] for x in content]
        else: raise ValueError('Smoke accepts user text only; tool_result and mixed blocks are rejected')
        prior=self.sessions.get(sid)
        if prior and messages[:-1]!=prior['history']: raise ValueError('History mismatch; no silent replay')
        if not prior and len(messages)!=1: raise ValueError('Initial history import is not implemented')
        if not prior:
            cid=str(uuid.uuid4())
            self.rpc('StartCascade',{'cascadeId':cid,'workspaceUris':[self.workspace.as_uri()],'source':'CORTEX_TRAJECTORY_SOURCE_CASCADE_CLIENT','trajectoryType':'CORTEX_TRAJECTORY_TYPE_CASCADE','interactionMode':'INTERACTION_MODE_INTERACTIVE'})
            # Explicit isolated smoke policy, not a future production default.
            self.rpc('UpdateConversationAnnotations',{'cascadeIds':[cid],'annotations':{'permissionPreset':'AGENT_PERMISSION_PRESET_TURBO'},'mergeAnnotations':True})
            prior={'cid':cid,'history':[]}; self.sessions[sid]=prior
        cid=prior['cid']
        baseline=self.rpc('GetCascadeTrajectory',{'cascadeId':cid})
        floor=len(baseline.get('trajectory',{}).get('steps',[]))
        request={'cascadeId':cid,'items':[{'text':text} for text in texts],'cascadeConfig':{'plannerConfig':{'planModel':self.model}},'customAgentSpec':{'builtinAgent':{'defaultAgent':{'isInteractive':True,'surface':'AGENT_SURFACE_HUB'}}}}
        self.rpc('SendUserCascadeMessage',request)
        case={'sessionId':sid,'cascadeId':cid,'inputTexts':texts,'steps':[]}; self.report['turns'].append(case)
        deadline=time.monotonic()+150; emitted={}; blocks={}; result_parts={}
        emit('message_start',{'type':'message_start','message':{'id':'msg_'+uuid.uuid4().hex,'type':'message','role':'assistant','model':self.model_id,'content':[],'stop_reason':None,'usage':None}})
        try:
            while time.monotonic()<deadline:
                trajectory=self.rpc('GetCascadeTrajectory',{'cascadeId':cid})
                steps=trajectory.get('trajectory',{}).get('steps',[])[floor:]
                case['status']=trajectory.get('status'); case['steps']=[]
                for index,step in enumerate(steps):
                    p=step.get('plannerResponse',{}); text=p.get('response','')
                    row={'type':step.get('type'),'status':step.get('status')}
                    if p.get('toolCalls'): row['tools']=[{'name':t.get('name'),'argumentsJson':t.get('argumentsJson')} for t in p['toolCalls']]
                    if text: row['response']=text
                    case['steps'].append(row)
                    if text:
                        old=emitted.get(index,'')
                        if not text.startswith(old): raise RuntimeError('Non-append response; cannot silently corrupt SSE')
                        if index not in blocks:
                            blocks[index]=len(blocks); emit('content_block_start',{'type':'content_block_start','index':blocks[index],'content_block':{'type':'text','text':''}})
                        if len(text)>len(old): emit('content_block_delta',{'type':'content_block_delta','index':blocks[index],'delta':{'type':'text_delta','text':text[len(old):]}})
                        emitted[index]=text; result_parts[index]=text
                self.save()
                if steps and any(s.get('plannerResponse',{}).get('response') for s in steps) and trajectory.get('status')=='CASCADE_RUN_STATUS_IDLE': break
                if any(s.get('status')=='CORTEX_STEP_STATUS_ERROR' for s in steps): raise RuntimeError('LS tool step failed')
                time.sleep(.5)
            else: raise TimeoutError('LS did not complete within smoke deadline')
            for index in blocks.values(): emit('content_block_stop',{'type':'content_block_stop','index':index})
            result='\n'.join(result_parts[k] for k in sorted(result_parts))
            case['response']=result
            emit('message_delta',{'type':'message_delta','delta':{'stop_reason':'end_turn','stop_sequence':None},'usage':None})
            emit('message_stop',{'type':'message_stop'})
            prior['history']=messages+[{'role':'assistant','content':result}]
            self.save(); return result
        except BaseException:
            self.rpc('CancelCascadeInvocation',{'cascadeId':cid}); raise

    def close(self):
        if self.proc and self.proc.poll() is None:
            self.proc.stdin.close()
            try: self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                self.proc.terminate(); self.proc.wait(timeout=10); self.report['forcedCleanup']=True
        self.report['processExited']=self.proc is not None and self.proc.poll() is not None
        self.report['exitCode']=self.proc.returncode if self.proc else None; self.save()

def main():
    out=Path(sys.argv[1]).resolve(); out.mkdir(parents=True,exist_ok=True)
    report={'date':'2026-11-26','scope':'HTTP smoke adapter, real LS-owned tools; production Rust bridge unchanged','outbound':[],'turns':[],'http':[]}
    def save(): (out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
    engine=Engine(report,save); lock=threading.Lock(); auth=secrets.token_hex(24)
    class Handler(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_POST(self):
            if self.path!='/v1/messages': self.send_error(404); return
            if self.headers.get('Authorization')!='Bearer '+auth: self.send_error(401); return
            body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            streaming=body.get('stream',False); events=[]; started=False
            def emit(name,payload):
                nonlocal started
                events.append({'event':name,'data':payload})
                if streaming:
                    if not started:
                        self.send_response(200); self.send_header('Content-Type','text/event-stream'); self.end_headers(); started=True
                    self.wfile.write(('event: '+name+'\ndata: '+json.dumps(payload,ensure_ascii=False)+'\n\n').encode()); self.wfile.flush()
            try:
                with lock: text=engine.request(body,emit)
                if not streaming:
                    encoded=json.dumps({'id':'msg_'+uuid.uuid4().hex,'type':'message','role':'assistant','model':engine.model_id,'content':[{'type':'text','text':text}],'stop_reason':'end_turn','usage':None}).encode()
                    self.send_response(200); self.send_header('Content-Type','application/json'); self.end_headers(); self.wfile.write(encoded)
                report['http'].append({'stream':streaming,'events':events,'status':200}); save()
            except Exception as exc:
                report['http'].append({'stream':streaming,'error':str(exc)}); save()
                if not started:
                    self.send_response(400 if isinstance(exc,ValueError) else 502); self.end_headers(); self.wfile.write(json.dumps({'error':str(exc)}).encode())
                else: emit('error',{'type':'error','error':{'type':'api_error','message':str(exc)}})
    server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    try:
        marker='USER_DATA_'+secrets.token_hex(10)
        (engine.workspace/'sample.txt').write_text(marker,encoding='utf-8')
        system='FORBIDDEN_SYSTEM_'+secrets.token_hex(8); tool='FORBIDDEN_TOOL_'+secrets.token_hex(8)
        prompt='读取 sample.txt，把它的内容原样写入 copied.txt，然后告诉我文件内容。'
        history=[{'role':'user','content':[{'type':'text','text':prompt}]}]
        fixture={'model':'ls-smoke','system':[{'type':'text','text':system}],'tools':[{'name':'unused_client_tool','description':tool,'input_schema':{'type':'object'}}],'messages':history,'metadata':{'session_id':'smoke-session'},'stream':True}
        def post(body):
            req=urllib.request.Request(f'http://127.0.0.1:{server.server_port}/v1/messages',data=json.dumps(body).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+auth})
            with urllib.request.urlopen(req,timeout=170) as response: return response.read().decode()
        print(json.dumps({'stage':'http_first_turn','pid':report['pid'],'model':engine.model_id}),flush=True)
        first=post(fixture); (out/'first.sse').write_text(first,encoding='utf-8')
        assert 'event: message_stop' in first and 'event: error' not in first, first[-600:]
        text=''.join(json.loads(line[6:])['delta']['text'] for line in first.splitlines() if line.startswith('data: ') and json.loads(line[6:]).get('type')=='content_block_delta')
        assert marker in text
        assert (engine.workspace/'copied.txt').read_text(encoding='utf-8')==marker
        history=history+[{'role':'assistant','content':text},{'role':'user','content':'刚才文件里的内容是什么？直接回答内容。'}]
        fixture.update(messages=history,stream=False)
        print(json.dumps({'stage':'http_second_turn','fileCopyVerified':True}),flush=True)
        second=json.loads(post(fixture)); assert marker in second['content'][0]['text']
        sent=[r['body'] for r in report['outbound'] if r['method']=='SendUserCascadeMessage']
        assert len(sent)==2 and sent[0]['items']==[{'text':prompt}] and sent[1]['items']==[{'text':history[-1]['content']}]
        assert sent[0]['cascadeId']==sent[1]['cascadeId']
        serialized=json.dumps(report['outbound']); assert system not in serialized and tool not in serialized
        forbidden={'system','developer','instructions','systemPrompt','systemPromptSections','promptSectionCustomization'}
        def check(value):
            if isinstance(value,dict): return not (forbidden & value.keys()) and all(check(v) for v in value.values())
            if isinstance(value,list): return all(check(v) for v in value)
            return True
        assert all(check(b) for b in sent)
        report['checks']={'httpSse':True,'httpJson':True,'nativeFileCopy':True,'sameCascadeTwoTurns':True,'secondTurnRecallsMarker':True,'systemSentinelAbsent':True,'toolDescriptionSentinelAbsent':True,'onlyUserTextItems':True,'noBridgeInstructionFields':True}
        report['fileEvidence']={'content':marker,'sha256':hashlib.sha256((engine.workspace/'copied.txt').read_bytes()).hexdigest()}
        report['passed']=True
    except Exception as exc:
        report['passed']=False; report['error']={'type':type(exc).__name__,'message':str(exc)}
    finally:
        server.shutdown(); server.server_close(); engine.close(); save()
    print(json.dumps({k:v for k,v in report.items() if k not in ('outbound','turns','http')},ensure_ascii=True),flush=True)
    return 0 if report.get('passed') else 1

if __name__=='__main__': sys.exit(main())
