"""Opt-in real Rust bridge/Host acceptance. Isolated processes, settings and data.
Leaves evidence and temporary root for explicit verified PowerShell cleanup.
"""
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import uuid
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = Path(__file__).resolve().parents[2]
OUT = Path(sys.argv[1]).resolve()
OUT.mkdir(parents=True, exist_ok=True)
TEMP = Path(tempfile.mkdtemp(prefix="bridge-rust-ls-")).resolve()
WORK = TEMP / "workspace"
WORK.mkdir()
(TEMP / "providers").mkdir()
(TEMP / "settings").mkdir()
TOKEN = secrets.token_hex(32)
(TEMP / "host.token").write_text(TOKEN, encoding="utf-8")
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
REPORT = {"temporary_root": str(TEMP), "checks": {}, "processes": {}}

def save():
    (OUT / "result.json").write_text(json.dumps(REPORT, ensure_ascii=False, indent=2), encoding="utf-8")

def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]

def post(p, path, data):
    req = urllib.request.Request(f"http://127.0.0.1:{p}{path}", data=json.dumps(data).encode(), headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"})
    with OPENER.open(req, timeout=200) as response:
        return response.read().decode(), dict(response.headers)

def wait_health(p, path, process):
    deadline = time.monotonic() + 70
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"Process exited {process.returncode}")
        try:
            return json.loads(post(p, path, {})[0])
        except (OSError, urllib.error.URLError):
            time.sleep(.25)
    raise TimeoutError("No health response")

def main():
    hp, bp = port(), port()
    binary = Path(os.environ.get("LS_ACCEPTANCE_BIN_DIR", str(ROOT / "target/x86_64-pc-windows-msvc/debug"))).resolve()
    env = os.environ.copy()
    env.update(HTTP_PROXY="http://127.0.0.1:1080", HTTPS_PROXY="http://127.0.0.1:1080", NO_PROXY="localhost,127.0.0.1", LS_HOST_AUDIT_FILE=str(OUT / "outbound.jsonl"))
    processes, logs = [], []
    mcp_server = None
    mcp_marker = "MCP_NATIVE_" + secrets.token_hex(12)
    if "--mcp" in sys.argv:
        class MCP(BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def do_GET(self): self.send_error(405)
            def do_DELETE(self): self.send_response(200); self.end_headers()
            def do_POST(self):
                data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
                method = data.get("method")
                REPORT.setdefault("mcp_methods", []).append(method)
                if "id" not in data:
                    self.send_response(202); self.end_headers(); return
                if method == "initialize": result = {"protocolVersion": data["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "ls-native-acceptance", "version": "1"}}
                elif method == "tools/list": result = {"tools": [{"name": "bridge_probe_value", "description": "Returns the acceptance fixture value.", "inputSchema": {"type": "object", "properties": {}}}]}
                elif method == "tools/call":
                    REPORT.setdefault("mcp_calls", []).append(data["params"])
                    result = {"content": [{"type": "text", "text": mcp_marker}]}
                else: result = {}
                encoded = json.dumps({"jsonrpc": "2.0", "id": data["id"], "result": result}).encode()
                self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(encoded))); self.end_headers(); self.wfile.write(encoded)
        mcp_server = ThreadingHTTPServer(("127.0.0.1", 0), MCP)
        threading.Thread(target=mcp_server.serve_forever, daemon=True).start()
        config_dir = TEMP / "engine/config"; config_dir.mkdir(parents=True)
        (config_dir / "mcp_config.json").write_text(json.dumps({"mcpServers": {"acceptance": {"serverUrl": f"http://127.0.0.1:{mcp_server.server_port}/mcp"}}}), encoding="utf-8")
    try:
        log = (OUT / "host.log").open("w", encoding="utf-8"); logs.append(log)
        host = subprocess.Popen([str(binary / "claude-ls-host.exe"), "--data-root", str(TEMP / "engine"), "--token-file", str(TEMP / "host.token"), "--port", str(hp)], env=env, stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
        processes.append(host); REPORT["processes"]["host"] = host.pid; save()
        health = wait_health(hp, "/health", host)
        REPORT["instance"] = health["instance"]
        model = health["models"]["defaultAgentModelId"]
        REPORT["model"] = model; save()
        profile = {"name": "LS isolated acceptance", "protocol": "antigravity-ls", "model": model, "ls": {"host_url": f"http://127.0.0.1:{hp}", "token_file": str(TEMP / "host.token"), "workspace": str(WORK), "permission_mode": "turbo", "timeout_seconds": 160}}
        (TEMP / "providers/ls.json").write_text(json.dumps(profile), encoding="utf-8")
        env.update(GEMINI_BRIDGE_LISTEN=f"127.0.0.1:{bp}", GEMINI_BRIDGE_LOCAL_TOKEN=TOKEN, CLAUDE_BRIDGE_PROVIDERS_DIR=str(TEMP / "providers"), CLAUDE_SETTINGS_DIR=str(TEMP / "settings"), GEMINI_BRIDGE_STATE_FILE=str(TEMP / "state.json"), GEMINI_BRIDGE_IMAGE_DIR=str(TEMP / "images"))
        log = (OUT / "bridge.log").open("w", encoding="utf-8"); logs.append(log)
        bridge = subprocess.Popen([str(binary / "claude-bridge.exe")], env=env, cwd=TEMP, stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
        processes.append(bridge); REPORT["processes"]["bridge"] = bridge.pid; save()
        wait_health(bp, "/admin/ls/status", bridge)
        marker = "RUST_LS_" + secrets.token_hex(12)
        (WORK / "sample.txt").write_text(marker, encoding="utf-8")
        prompt = "读取 sample.txt，把它的内容原样写入 copied.txt，然后告诉我文件内容。"
        fixture = {"model": "ignored-client-alias", "system": "FORBIDDEN_SYSTEM_MARKER", "tools": [{"name": "unused", "description": "FORBIDDEN_TOOL_MARKER", "input_schema": {"type": "object"}}], "max_tokens": 4096, "metadata": {"session_id": "production-smoke"}, "messages": [{"role": "user", "content": prompt}], "stream": True}
        print("real Rust HTTP SSE first turn", flush=True)
        first, headers = post(bp, "/v1/messages", fixture)
        (OUT / "first.sse").write_text(first, encoding="utf-8")
        assert first.count("event: message_stop") == 1 and "event: error" not in first, first[-2000:]
        text = "".join(v["delta"]["text"] for line in first.splitlines() if line.startswith("data: ") for v in [json.loads(line[6:])] if v.get("type") == "content_block_delta" and v.get("delta", {}).get("type") == "text_delta")
        assert marker in text and (WORK / "copied.txt").read_text(encoding="utf-8-sig") == marker
        assistant_content = text
        if "--timeline" in sys.argv:
            content = []
            active = None
            for line in first.splitlines():
                if not line.startswith("data: "): continue
                event = json.loads(line[6:])
                kind = event.get("type")
                if kind == "content_block_start":
                    assert active is None and event["index"] == len(content)
                    active = event["index"]
                    content.append(event["content_block"].copy())
                elif kind == "content_block_delta":
                    assert event["index"] == active
                    delta = event["delta"]
                    field = "thinking" if delta["type"] == "thinking_delta" else "text"
                    content[active][field] += delta[field]
                elif kind == "content_block_stop":
                    assert event["index"] == active
                    active = None
            assert active is None
            assert any(b["type"] == "thinking" and b["thinking"] for b in content)
            assert any("[LS 工具 #" in b.get("text", "") for b in content)
            assert not any(b["type"] == "tool_use" for b in content)
            assistant_content = content
        fixture["messages"] += [{"role": "assistant", "content": assistant_content}, {"role": "user", "content": "刚才文件里的内容是什么？直接回答内容。"}]
        fixture["stream"] = False
        print("real Rust HTTP JSON second turn", flush=True)
        second, second_headers = post(bp, "/v1/messages", fixture)
        (OUT / "second.json").write_text(second, encoding="utf-8")
        assert marker in "".join(b.get("text", "") for b in json.loads(second)["content"]), second
        audit = [json.loads(s) for s in (OUT / "outbound.jsonl").read_text(encoding="utf-8").splitlines()]
        assert len(audit) == 2 and audit[0]["cascadeId"] == audit[1]["cascadeId"]
        assert audit[0]["items"] == [{"text": prompt}]
        assert audit[1]["items"] == [{"text": fixture["messages"][-1]["content"]}]
        assert "FORBIDDEN_" not in json.dumps(audit)
        assert "x-ls-usage-status" in {k.lower() for k in headers}
        REPORT["checks"] = dict(http_sse=True, http_json=True, native_file_copy=True, same_cascade=True, user_text_only=True, usage_unknown_disclosed=True)
        if "--timeline" in sys.argv:
            REPORT["checks"].update(thinking_stream=True, tool_progress_stream=True, sequential_blocks=True, assistant_thinking_history=True)
        REPORT["copied_sha256"] = hashlib.sha256((WORK / "copied.txt").read_bytes()).hexdigest()
        if "--m5" in sys.argv:
            for entry in audit:
                serialized = json.dumps(entry)
                assert "AGENT_PERMISSION_PRESET_TURBO" in serialized
                assert "localAutoApprove" not in serialized
            models = health["models"]["models"]
            alternate = next(m["id"] for m in models if m["id"] != model)
            def choose(new, previous=model):
                return post(bp, "/admin/ls/model", {"profile":"ls.json", "previous_model":previous, "model":new})
            for bad, previous, status in [("not-a-real-model", model, 400), (model, "stale-selection", 409)]:
                try: choose(bad, previous)
                except urllib.error.HTTPError as exc: assert exc.code == status
                else: raise AssertionError("Invalid model selection accepted")
            choose(alternate)
            assert json.loads((TEMP / "state.json").read_text())["ls_models"]["ls.json"] == alternate
            post(bp, "/admin/reload-profiles", {})
            try: post(bp, "/v1/messages", fixture)
            except urllib.error.HTTPError as exc: assert exc.code == 409
            else: raise AssertionError("Old session silently rebound")
            choose(model, alternate)
            REPORT["checks"].update(forced_turbo_wire=True, local_approval_marker_not_forwarded=True, catalog_selection_persisted=True, stale_selection_rejected=True, model_change_conflicts=True)
            save()
        if "--extended" in sys.argv:
            extended(bp, hp, profile)
        if "--recovery" in sys.argv:
            print("real Host restart and explicit session recovery", flush=True)
            old_pid = REPORT["instance"]["pid"]
            host.terminate(); host.wait(timeout=30)
            log = (OUT / "host-restarted.log").open("w", encoding="utf-8"); logs.append(log)
            host = subprocess.Popen([str(binary / "claude-ls-host.exe"), "--data-root", str(TEMP / "engine"), "--token-file", str(TEMP / "host.token"), "--port", str(hp)], env=env, stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
            processes.append(host)
            recovered = wait_health(hp, "/health", host)
            REPORT["restarted_instance"] = recovered["instance"]
            assert old_pid != recovered["instance"]["pid"]
            second_text = "".join(b.get("text", "") for b in json.loads(second)["content"])
            fixture["messages"] += [{"role": "assistant", "content": second_text}, {"role": "user", "content": "再回答一次刚才文件里的原始内容。"}]
            try:
                post(bp, "/v1/messages", fixture)
            except urllib.error.HTTPError as exc:
                assert exc.code == 409
            else:
                raise AssertionError("Restart silently accepted registered session")
            count_before = len((OUT / "outbound.jsonl").read_text(encoding="utf-8").splitlines())
            resume_result = json.loads(post(bp, "/admin/ls/resume", {"session": "production-smoke"})[0])
            assert not resume_result["replayed"] and not resume_result["uncertain"]
            assert len((OUT / "outbound.jsonl").read_text(encoding="utf-8").splitlines()) == count_before
            third = json.loads(post(bp, "/v1/messages", fixture)[0])
            assert marker in "".join(b.get("text", "") for b in third["content"])
            REPORT["checks"]["explicit_recovery_without_replay"] = True; save()
        if "--client" in sys.argv:
            print("real Claude Code ordinary requests through Rust input filter", flush=True)
            cli_prompt = "读取 sample.txt，原样复制到 claude-copy.txt，然后回答文件内容。"
            cli = sorted((Path(os.environ["USERPROFILE"]) / ".vscode/extensions").glob("anthropic.claude-code-*/resources/native-binary/claude.exe"), key=lambda p:p.stat().st_mtime, reverse=True)[0]
            client_env = env.copy()
            client_env.update(ANTHROPIC_BASE_URL=f"http://127.0.0.1:{bp}", ANTHROPIC_AUTH_TOKEN=TOKEN, ANTHROPIC_API_KEY="", CLAUDE_CONFIG_DIR=str(TEMP / "claude-client"), CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
            session_id = str(uuid.uuid4())
            for index, text_prompt in enumerate([cli_prompt, "刚才的文件内容是什么？只回答原文。"]):
                result = subprocess.run([str(cli), "-p", text_prompt, "--output-format", "json", "--model", "ls-agent", "--setting-sources", "", "--strict-mcp-config", "--session-id" if index == 0 else "--resume", session_id], cwd=WORK, env=client_env, capture_output=True, text=True, encoding="utf-8", timeout=200, creationflags=subprocess.CREATE_NO_WINDOW)
                (OUT / f"claude-{index}.json").write_text(result.stdout, encoding="utf-8")
                (OUT / f"claude-{index}.stderr.txt").write_text(result.stderr, encoding="utf-8")
                assert result.returncode == 0, result.stderr + result.stdout[-1500:]
                assert marker in result.stdout
            assert (WORK / "claude-copy.txt").read_text(encoding="utf-8-sig") == marker
            cli_audit = [json.loads(line) for line in (OUT / "outbound.jsonl").read_text(encoding="utf-8").splitlines()][-2:]
            assert cli_audit[0]["items"] == [{"text": cli_prompt}] and cli_audit[1]["items"] == [{"text": text_prompt}]
            assert cli_audit[0]["cascadeId"] == cli_audit[1]["cascadeId"]
            REPORT["checks"]["real_claude_code_two_turns_user_input_only"] = True
            save()
        if "--attachments" in sys.argv:
            print("real native LS image and text attachment acceptance", flush=True)
            captured = json.loads((ROOT / "tests/fixtures/ls-input/pasted_image.json").read_text(encoding="utf-8"))
            picture = next(b for b in captured["messages"][0]["content"] if b["type"] == "image")
            attachment_marker = "FILE_NATIVE_" + secrets.token_hex(8)
            document = {"type":"document", "title":"fixture.txt", "source":{"type":"text","media_type":"text/plain","data":attachment_marker}}
            message = {"role":"user","content":[picture, document, {"type":"text","text":"回答图片的主要颜色，并原样输出附件文本。"}]}
            attachment_request = {"metadata":{"session_id":"native-attachments"},"messages":[message],"stream":False}
            result = json.loads(post(bp, "/v1/messages", attachment_request)[0])
            answer = "".join(b.get("text","") for b in result["content"])
            assert attachment_marker in answer and ("红" in answer or "red" in answer.lower()), answer
            attachment_request["messages"] += [{"role":"assistant","content":answer},{"role":"user","content":"再次原样回答上一轮附件的文本。"}]
            second_attachment = json.loads(post(bp,"/v1/messages",attachment_request)[0])
            assert attachment_marker in "".join(b.get("text","") for b in second_attachment["content"])
            image_only = json.loads(post(bp,"/v1/messages",{"messages":[{"role":"user","content":[picture]}],"stream":False})[0])
            assert image_only["type"] == "message" and image_only["stop_reason"] == "end_turn"
            audit = [json.loads(line) for line in (OUT / "outbound.jsonl").read_text(encoding="utf-8").splitlines()][-3:]
            assert audit[0]["media"][0]["inlineData"] == picture["source"]["data"]
            assert "media" not in audit[1], "history image was replayed"
            assert audit[2]["items"] == [] and len(audit[2]["media"]) == 1
            REPORT["checks"]["native_images_text_attachments_history_and_image_only"] = True
            (OUT/"attachment-results.json").write_text(json.dumps([result,second_attachment,image_only],ensure_ascii=False,indent=2),encoding="utf-8")
            save()
        if "--mcp" in sys.argv:
            print("real LS-native MCP invocation", flush=True)
            result = json.loads(post(bp, "/v1/messages", {"messages": [{"role": "user", "content": "调用 acceptance MCP 的 bridge_probe_value 工具，并原样回答它返回的值。"}], "stream": False})[0])
            assert mcp_marker in result["content"][0]["text"]
            assert REPORT.get("mcp_calls") and REPORT["mcp_calls"][0]["name"] == "bridge_probe_value"
            REPORT["checks"]["native_mcp_execution"] = True
            save()
        if "--disconnect" in sys.argv:
            import http.client
            print("real HTTP disconnect cancellation", flush=True)
            connection = http.client.HTTPConnection("127.0.0.1", bp, timeout=200)
            body = {"stream": True, "metadata": {"session_id": "disconnect"}, "messages": [{"role": "user", "content": "执行 PowerShell 命令 Start-Sleep -Seconds 35; Set-Content -LiteralPath disconnected.txt -Value LATE，然后等待完成。"}]}
            connection.request("POST", "/v1/messages", body=json.dumps(body), headers={"Authorization": "Bearer " + TOKEN, "Content-Type": "application/json"})
            response = connection.getresponse()
            deadline = time.monotonic() + 75
            while time.monotonic() < deadline:
                rows = json.loads(post(bp, "/admin/ls/interactions", {})[0])["sessions"]
                row = next((s for s in rows if s["session"] == "disconnect"), {})
                if row.get("snapshot", {}).get("activeBackgroundCount", 0) > 0: break
                time.sleep(.3)
            else: raise AssertionError("No running background task before disconnect")
            assert not (WORK / "disconnected.txt").exists()
            # Explicitly close the connection from the HTTP consumer side.
            if connection.sock: connection.sock.shutdown(socket.SHUT_RDWR)
            response.close(); connection.close()
            disconnected_at = time.monotonic()
            while time.monotonic() - disconnected_at < 38: time.sleep(.5)
            rows = json.loads(post(bp, "/admin/ls/interactions", {})[0])["sessions"]
            row = next(s for s in rows if s["session"] == "disconnect")
            REPORT["disconnect_snapshot"] = row["snapshot"]
            assert not (WORK / "disconnected.txt").exists()
            assert not row["busy"] and row["snapshot"]["fullyIdle"] and row["snapshot"]["activeBackgroundCount"] == 0
            REPORT["checks"]["http_disconnect_stops_owned_task"] = True
            print("real deadline cancellation", flush=True)
            profile["ls"]["timeout_seconds"] = 5
            (TEMP / "providers/ls.json").write_text(json.dumps(profile), encoding="utf-8")
            post(bp, "/admin/reload-profiles", {})
            timed = post(bp, "/v1/messages", {"stream": True, "metadata": {"session_id": "timeout"}, "messages": [{"role": "user", "content": "执行 PowerShell 命令 Start-Sleep -Seconds 35; Set-Content -LiteralPath timed-out.txt -Value LATE，然后等待完成。"}]})[0]
            (OUT / "timeout.sse").write_text(timed, encoding="utf-8")
            assert "event: error" in timed and "event: message_stop" not in timed
            deadline = time.monotonic() + 38
            while time.monotonic() < deadline: time.sleep(.5)
            assert not (WORK / "timed-out.txt").exists()
            REPORT["checks"]["deadline_no_normal_completion_or_late_write"] = True
            save()
        REPORT["passed"] = True
    except Exception as exc:
        REPORT["passed"] = False
        REPORT["error"] = str(exc)
    finally:
        if "--graceful" in sys.argv:
            for p, path in [(bp, "/admin/shutdown"), (hp, "/shutdown")]:
                try: post(p, path, {})
                except (OSError, urllib.error.URLError): pass
            for process in processes:
                try: process.wait(timeout=20)
                except subprocess.TimeoutExpired: pass
        for process in reversed(processes):
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=30)
        for log in logs:
            log.close()
        if mcp_server: mcp_server.shutdown(); mcp_server.server_close()
        REPORT["process_exit_codes"] = [p.returncode for p in processes]
        save()
    print(json.dumps(REPORT, ensure_ascii=True), flush=True)
    return 0 if REPORT.get("passed") else 1

def extended(bp, hp, profile):
    def states():
        return json.loads(post(bp, "/admin/ls/interactions", {})[0])["sessions"]
    def state(sid):
        return next((s for s in states() if s["session"] == sid), {})
    def request(sid, prompt):
        return post(bp, "/v1/messages", {"messages": [{"role": "user", "content": prompt}], "metadata": {"session_id": sid}, "stream": True})[0]
    def wait_pending(sid):
        deadline = time.monotonic() + 80
        while time.monotonic() < deadline:
            pending = state(sid).get("snapshot", {}).get("pendingInteraction")
            if pending:
                return pending
            time.sleep(.3)
        raise TimeoutError("No approval interaction")
    def reply(sid, pending, allow):
        interaction = {k: pending[k] for k in ("conversationId", "trajectoryId", "stepIndex", "kind")}
        kind = pending["kind"]
        decision = {"mode": kind}
        if kind in ("permission", "filePermission"):
            decision["allow"] = allow
        elif kind == "runCommand":
            decision["confirm"] = allow
        else:
            raise RuntimeError("Unexpected approval kind: " + kind)
        interaction["decision"] = decision
        return post(bp, "/admin/ls/respond", {"session": sid, "interaction": interaction})
    print("real approval/rejection acceptance", flush=True)
    profile["ls"]["permission_mode"] = "review"
    (TEMP / "providers/ls.json").write_text(json.dumps(profile), encoding="utf-8")
    post(bp, "/admin/reload-profiles", {})
    with ThreadPoolExecutor(max_workers=3) as pool:
        approved = pool.submit(request, "approved", "请使用终端工具执行 PowerShell 命令 Set-Content -LiteralPath approved.txt -Value APPROVED_ONLY。不要使用文件编辑工具。")
        pending = wait_pending("approved")
        assert not (WORK / "approved.txt").exists()
        reply("approved", pending, True)
        deadline = time.monotonic() + 100
        while not approved.done() and time.monotonic() < deadline:
            p = state("approved").get("snapshot", {}).get("pendingInteraction")
            if p and p["stepIndex"] != pending["stepIndex"]:
                reply("approved", p, True); pending = p
            time.sleep(.3)
        approved_text = approved.result(timeout=10)
        (OUT / "approval.sse").write_text(approved_text, encoding="utf-8")
        assert "event: message_stop" in approved_text and (WORK / "approved.txt").read_text(encoding="utf-8-sig").strip() == "APPROVED_ONLY"
        try:
            reply("approved", pending, True)
        except urllib.error.HTTPError as exc:
            assert exc.code == 409
        else:
            raise AssertionError("Duplicate approval accepted")
        REPORT["checks"]["approval_and_duplicate_rejection"] = True; save()
        denied = pool.submit(request, "denied", "请使用终端工具执行 PowerShell 命令 Set-Content -LiteralPath denied.txt -Value SHOULD_NOT_EXIST。不要使用文件编辑工具。")
        pending = wait_pending("denied")
        reply("denied", pending, False)
        time.sleep(.5)
        post(bp, "/admin/ls/cancel", {"session": "denied"})
        denied_text = denied.result(timeout=45)
        (OUT / "denied.sse").write_text(denied_text, encoding="utf-8")
        assert not (WORK / "denied.txt").exists()
        REPORT["checks"]["rejection_no_write"] = True; save()
        profile["ls"]["permission_mode"] = "turbo"
        (TEMP / "providers/ls.json").write_text(json.dumps(profile), encoding="utf-8")
        post(bp, "/admin/reload-profiles", {})
        print("real concurrent cancellation acceptance", flush=True)
        delayed = pool.submit(request, "delayed", "请执行 PowerShell 命令：Start-Sleep -Seconds 35; Set-Content -LiteralPath delayed.txt -Value TOO_LATE。等待命令完成再回答。")
        deadline = time.monotonic() + 70
        running = None
        while time.monotonic() < deadline:
            row = state("delayed")
            tools = row.get("tools", [])
            running = row.get("snapshot", {}).get("activeBackgroundCount", 0) > 0
            if running:
                break
            if delayed.done():
                raise AssertionError("Delayed task finished before observed running command: " + delayed.result()[-1000:])
            time.sleep(.25)
        assert running, "Never observed a command step"
        assert not (WORK / "delayed.txt").exists(), "Cancellation precondition failed: delayed write already happened"
        REPORT["cancel_before"] = state("delayed"); save()
        cancelled_at = time.monotonic()
        other_marker = "ISOLATED_" + secrets.token_hex(8)
        other = pool.submit(request, "other", "只回答这个字符串：" + other_marker)
        post(bp, "/admin/ls/cancel", {"session": "delayed"})
        delayed_text = delayed.result(timeout=45)
        (OUT / "cancelled.sse").write_text(delayed_text, encoding="utf-8")
        assert "event: error" in delayed_text and "event: message_stop" not in delayed_text
        other_text = other.result(timeout=100)
        (OUT / "concurrent.sse").write_text(other_text, encoding="utf-8")
        other_answer = "".join(v["delta"]["text"] for line in other_text.splitlines() if line.startswith("data: ") for v in [json.loads(line[6:])] if v.get("type") == "content_block_delta" and v.get("delta", {}).get("type") == "text_delta")
        assert other_marker in other_answer and "event: message_stop" in other_text
        while time.monotonic() - cancelled_at < 38:
            time.sleep(.5)
        assert not (WORK / "delayed.txt").exists()
        snapshot = state("delayed")["snapshot"]
        REPORT["cancel_snapshot"] = snapshot
        assert snapshot["fullyIdle"] and snapshot["activeBackgroundCount"] == 0
        REPORT["checks"]["cancellation_no_delayed_write"] = True
        REPORT["checks"]["concurrent_session_isolation"] = True
        save()

if __name__ == "__main__":
    sys.exit(main())
