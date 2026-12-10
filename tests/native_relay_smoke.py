"""Exercise a release binary against a loopback HTTP and WebSocket fixture."""
import argparse
import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.server.seen.append((self.path, self.headers, data))
        if self.path == "/v1beta/interactions":
            self.reply({"id":"test-interaction","status":"completed","steps":[
                {"type":"model_output","content":[{"type":"text","text":"blue"}]}]})
        elif self.path.endswith(":countTokens"):
            self.reply({"totalTokens": 123})
        elif self.path.startswith("/v1/files"):
            self.reply({"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()})
        elif "stream" in self.path or data == b'{"stream":true}':
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(b"data: first\n\n")
            self.wfile.flush()
            # A buffering relay will deadlock until the client socket times out.
            if self.server.release_tail.wait(8):
                self.wfile.write(b"data: last\n\n")
            self.close_connection = True
        else:
            self.reply({"native": json.loads(data)})

    def do_GET(self):
        self.server.seen.append((self.path, self.headers, b""))
        if self.headers.get("Upgrade", "").lower() != "websocket":
            self.reply({"path": self.path})
            return
        key = self.headers["Sec-WebSocket-Key"]
        accept = hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", base64.b64encode(accept).decode())
        self.end_headers()
        self.connection.settimeout(5)
        assert self.rfile.read(2) == b"\x81\x82"
        mask = self.rfile.read(4)
        text = bytes(b ^ mask[i] for i, b in enumerate(self.rfile.read(2)))
        assert text == b"ok"
        self.wfile.write(b"\x81\x02" + text)
        self.wfile.flush()
        self.close_connection = True

    def reply(self, value):
        data = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def verify(exe, directory, upstream):
    with socket.socket() as available:
        available.bind(("127.0.0.1", 0))
        port = available.getsockname()[1]
    providers = directory / "providers"
    providers.mkdir()
    token = "native-smoke-local-token-" * 2
    for protocol, prefix in [("openai", "/v1"), ("gemini", "/v1beta"), ("anthropic", "")]:
        profile = {"protocol": protocol, "model": "demo", "api_key": "fixture-upstream-key",
                   "base_url": f"http://127.0.0.1:{upstream.server_port}{prefix}"}
        (providers / f"{protocol}.json").write_text(json.dumps(profile), encoding="utf8")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GEMINI_", "CLAUDE_"))}
    env.update(GEMINI_BRIDGE_LISTEN=f"127.0.0.1:{port}", GEMINI_BRIDGE_LOCAL_TOKEN=token,
               CLAUDE_SETTINGS_DIR=str(directory), CLAUDE_BRIDGE_PROVIDERS_DIR=str(providers),
               GEMINI_BRIDGE_STATE_FILE=str(directory / "state.json"))
    proc = subprocess.Popen([exe], cwd=directory, env=env, stdout=subprocess.DEVNULL,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))

    def request(method, path, body=None, headers=None):
        client = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        client.request(method, path, body, headers or {"Authorization": "Bearer " + token})
        return client, client.getresponse()

    def read(method, path, body=None, headers=None):
        client, response = request(method, path, body, headers)
        try:
            data = response.read()
            assert response.status == 200, (path, response.status, data)
            return json.loads(data)
        finally:
            client.close()

    try:
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError(f"bridge exited with {proc.returncode}")
            try:
                if read("GET", "/health")["status"] == "ok":
                    break
            except OSError:
                time.sleep(.05)
        else:
            raise RuntimeError("bridge did not start")

        for protocol, path, auth, ws in [
            ("openai", "/v1/responses", "authorization", "/v1/responses"),
            ("gemini", "/v1beta/models/demo:generateContent", "x-goog-api-key",
             "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"),
            ("anthropic", "/v1/messages", "x-api-key", None),
        ]:
            read("POST", "/admin/active-profile", json.dumps({"file": protocol + ".json"}),
                 {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
            headers = {auth: ("Bearer " if auth == "authorization" else "") + token,
                       "Content-Type": "application/json"}
            data = {"anthropic":{"model":"demo","messages":[{"role":"user","content":"test"}],"max_tokens":7},
                    "gemini":{"contents":[{"parts":[{"text":"test"}]}]},
                    "openai":{"model":"demo","input":"test","tools":[]}}[protocol]
            assert read("POST", path, json.dumps(data), headers)["native"] == data
            assert upstream.seen[-1][0] == path
            assert upstream.seen[-1][1][auth].endswith("fixture-upstream-key")
            if protocol == "gemini":
                messages = [{"role":"user","content":[
                    {"type":"image","source":{"type":"base64","media_type":"image/png","data":"cGl4ZWxz"}},
                    {"type":"text","text":"Which color?"}]}]
                claude = {"model":"bridge-router","messages":messages,"max_tokens":512,
                          "tools":[{"name":"read_file","input_schema":{"type":"object"}}]}
                local_headers = {"Authorization":"Bearer " + token, "Content-Type":"application/json"}
                reply = read("POST", "/v1/messages?beta=true", json.dumps(claude), local_headers)
                assert reply["type"] == "message" and reply["content"][0]["text"] == "blue"
                path_seen, headers_seen, payload = upstream.seen[-1]
                wire = json.loads(payload)
                assert path_seen == "/v1beta/interactions" and wire["model"] == "demo"
                assert headers_seen["x-goog-api-key"] == "fixture-upstream-key"
                assert "cGl4ZWxz" in json.dumps(wire["input"]) and wire["tools"][0]["name"] == "read_file"
                count = read("POST", "/v1/messages/count_tokens", json.dumps(claude), local_headers)
                assert count == {"input_tokens":123}
                assert upstream.seen[-1][0] == "/v1beta/models/demo:countTokens"
            upstream.release_tail.clear()
            stream_path = path.replace(":generateContent", ":streamGenerateContent?alt=sse")
            client, response = request("POST", stream_path, b'{"stream":true}', headers)
            try:
                assert response.status == 200 and response.getheader("Content-Type") == "text/event-stream"
                assert response.readline() == b"data: first\n"
                upstream.release_tail.set()
                assert response.read() == b"\ndata: last\n\n"
            finally:
                upstream.release_tail.set()
                client.close()
            if ws:
                websocket_headers = {**headers, "Upgrade":"websocket", "Connection":"Upgrade",
                                     "Sec-WebSocket-Version":"13","Sec-WebSocket-Key":"dGhlIHNhbXBsZSBub25jZQ=="}
                client, response = request("GET", ws, headers=websocket_headers)
                try:
                    assert response.status == 101
                    assert response.getheader("Sec-WebSocket-Accept") == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
                    client.sock.sendall(b"\x81\x82abcd" + bytes([ord("o") ^ 97, ord("k") ^ 98]))
                    assert response.fp.read(4) == b"\x81\x02ok"
                finally:
                    client.close()
            if protocol == "openai":
                binary = b"--native\r\nContent-Disposition: form-data; name=\"file\"; filename=\"demo.bin\"\r\n\r\n" + bytes(range(256)) * 36864 + b"\r\n--native--\r\n"
                result = read("POST", "/v1/files", binary, {**headers, "Content-Type":"multipart/form-data; boundary=native"})
                assert result == {"bytes":len(binary),"sha256":hashlib.sha256(binary).hexdigest()}
            print(f"{protocol}: raw JSON, incremental SSE" + (", WebSocket" if ws else "") +
                  (", 9 MiB multipart" if protocol == "openai" else ""))
        read("POST", "/admin/shutdown")
        assert proc.wait(timeout=8) == 0
    finally:
        upstream.release_tail.set()
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=8)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="native-relay-") as temp, ThreadingHTTPServer(("127.0.0.1",0), Upstream) as server:
        server.seen = []
        server.release_tail = threading.Event()
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            verify(args.exe.resolve(), Path(temp), server)
        finally:
            server.shutdown()
            thread.join()
