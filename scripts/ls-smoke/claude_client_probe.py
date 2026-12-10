"""Capture only structural provenance from a real isolated Claude Code request.
This probe returns a local fixture; it never sends client-injected text to LS.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

out=Path(sys.argv[1]).resolve();out.mkdir(parents=True,exist_ok=True)
root=Path(tempfile.mkdtemp(prefix="ls-claude-probe-")).resolve()
prompt="读取 sample.txt，把内容原样写入 copied.txt，然后告诉我内容。"
report={"temporary_root":str(root),"requests":[]}

class Handler(BaseHTTPRequestHandler):
    def log_message(self,*args):pass
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages=[]
        for message in body.get("messages",[]):
            blocks=message.get("content",[])
            if isinstance(blocks,str):blocks=[{"type":"text","text":blocks}]
            messages.append({"role":message.get("role"),"blocks":[{"type":b.get("type"),"exact_user_prompt":b.get("text")==prompt,"contains_user_prompt":prompt in b.get("text",""),"chars":len(b.get("text","")),"sha256":hashlib.sha256(b.get("text","").encode()).hexdigest(),"keys":sorted(b)} for b in blocks]})
        report["requests"].append({"path":self.path,"keys":sorted(body),"messages":messages,"metadata_keys":sorted(body.get("metadata",{})),"stream":body.get("stream"),"thinking":body.get("thinking"),"output_config":body.get("output_config")})
        m={"id":"msg_probe","type":"message","role":"assistant","model":body.get("model","test"),"content":[{"type":"text","text":"PROVENANCE_CAPTURED"}],"stop_reason":"end_turn","stop_sequence":None,"usage":{"input_tokens":1,"output_tokens":1}}
        if body.get("stream"):
            start=dict(m,content=[],stop_reason=None)
            events=[("message_start",{"type":"message_start","message":start}),("content_block_start",{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),("content_block_delta",{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"PROVENANCE_CAPTURED"}}),("content_block_stop",{"type":"content_block_stop","index":0}),("message_delta",{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":None},"usage":{"output_tokens":1}}),("message_stop",{"type":"message_stop"})]
            encoded="".join(f"event: {name}\ndata: {json.dumps(data)}\n\n" for name,data in events).encode()
            content_type="text/event-stream"
        else:encoded=json.dumps(m).encode();content_type="application/json"
        self.send_response(200);self.send_header("Content-Type",content_type);self.send_header("Content-Length",str(len(encoded)));self.end_headers();self.wfile.write(encoded)

server=ThreadingHTTPServer(("127.0.0.1",0),Handler)
threading.Thread(target=server.serve_forever,daemon=True).start()
extensions=Path(os.environ["USERPROFILE"])/".vscode/extensions"
cli=sorted(extensions.glob("anthropic.claude-code-*/resources/native-binary/claude.exe"),key=lambda p:p.stat().st_mtime,reverse=True)[0]
env=os.environ.copy();env.update(ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}",ANTHROPIC_AUTH_TOKEN="local-probe-token-not-a-credential",ANTHROPIC_API_KEY="",CLAUDE_CONFIG_DIR=str(root/"config"),CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",NO_PROXY="127.0.0.1,localhost")
try:
    completed=subprocess.run([str(cli),"-p",prompt,"--output-format","json","--model","ls-probe","--tools","","--setting-sources","","--strict-mcp-config","--no-session-persistence","--safe-mode"],env=env,cwd=root,capture_output=True,text=True,encoding="utf-8",timeout=90,creationflags=subprocess.CREATE_NO_WINDOW)
    report["exit_code"]=completed.returncode
    (out/"claude-output.json").write_text(completed.stdout,encoding="utf-8")
    (out/"claude-stderr.txt").write_text(completed.stderr,encoding="utf-8")
finally:server.shutdown();server.server_close()
(out/"structure.json").write_text(json.dumps(report,indent=2),encoding="utf-8")
print(json.dumps(report),flush=True)
sys.exit(report.get("exit_code",1))
