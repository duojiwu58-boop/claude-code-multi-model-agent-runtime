"""Real PDF acceptance against isolated Rust bridge, Host and official LS.

Usage: python pdf_acceptance.py OUTPUT_DIRECTORY
LS_ACCEPTANCE_BIN_DIR optionally selects built executables. Never changes the
installed service. Temporary root is recorded for verified PowerShell cleanup.
"""
import base64
import json
import os
from pathlib import Path
import secrets
import subprocess
import urllib.error

import production_bridge as p


def pdf(text):
    stream = f"BT /F1 12 Tf 36 720 Td ({text}) Tj ET".encode("ascii")
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Length " + str(len(stream)).encode() + b" >>\nstream\n" + stream + b"\nendstream",
    ]
    result = bytearray(b"%PDF-1.4\n")
    offsets = [0]
    for i, obj in enumerate(objects, 1):
        offsets.append(len(result))
        result.extend(f"{i} 0 obj\n".encode() + obj + b"\nendobj\n")
    xref = len(result)
    result.extend(b"xref\n0 6\n0000000000 65535 f \n")
    for offset in offsets[1:]:
        result.extend(f"{offset:010d} 00000 n \n".encode())
    result.extend(f"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode())
    return bytes(result)


def main():
    hp, bp = p.port(), p.port()
    binary = Path(os.environ.get("LS_ACCEPTANCE_BIN_DIR", str(p.ROOT / "target/x86_64-pc-windows-msvc/debug")))
    env = os.environ.copy()
    audit = p.OUT / "outbound.jsonl"
    env.update(HTTP_PROXY="http://127.0.0.1:1080", HTTPS_PROXY="http://127.0.0.1:1080", NO_PROXY="localhost,127.0.0.1", LS_HOST_AUDIT_FILE=str(audit))
    host = bridge = None
    logs = []
    try:
        def launch(name, args, cwd=None):
            log = (p.OUT / f"{name}.log").open("w", encoding="utf-8")
            logs.append(log)
            proc = subprocess.Popen(args, cwd=cwd, env=env, stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
            p.REPORT["processes"][name] = proc.pid
            p.save()
            return proc
        host = launch("host", [str(binary / "claude-ls-host.exe"), "--data-root", str(p.TEMP / "engine"), "--token-file", str(p.TEMP / "host.token"), "--port", str(hp)])
        health = p.wait_health(hp, "/health", host)
        p.REPORT["instance"] = health["instance"]
        model = health["models"]["defaultAgentModelId"]
        p.REPORT["model"] = model
        profile = {"name":"PDF acceptance", "protocol":"antigravity-ls", "model":model, "ls":{"host_url":f"http://127.0.0.1:{hp}", "token_file":str(p.TEMP / "host.token"), "workspace":str(p.WORK), "permission_mode":"turbo", "timeout_seconds":160}}
        (p.TEMP / "providers/ls.json").write_text(json.dumps(profile), encoding="utf-8")
        env.update(GEMINI_BRIDGE_LISTEN=f"127.0.0.1:{bp}", GEMINI_BRIDGE_LOCAL_TOKEN=p.TOKEN, CLAUDE_BRIDGE_PROVIDERS_DIR=str(p.TEMP / "providers"), CLAUDE_SETTINGS_DIR=str(p.TEMP / "settings"), GEMINI_BRIDGE_STATE_FILE=str(p.TEMP / "state.json"), GEMINI_BRIDGE_IMAGE_DIR=str(p.TEMP / "images"))
        bridge = launch("bridge", [str(binary / "claude-bridge.exe")], p.TEMP)
        p.wait_health(bp, "/admin/ls/status", bridge)
        marker = "PDF_NATIVE_" + secrets.token_hex(10)
        data = pdf(f"Verification code: {marker}. Values: 17 and 25. Please report the code and their sum.")
        (p.OUT / "fixture.pdf").write_bytes(data)
        doc = {"type":"document", "title":"native-proof.pdf", "source":{"type":"base64", "media_type":"application/pdf", "data":base64.b64encode(data).decode()}}
        request = {"model":"ls-test", "system":"FORBIDDEN_SYSTEM_MARKER", "max_tokens":2048, "metadata":{"session_id":"native-pdf"}, "stream":True, "messages":[{"role":"user", "content":[{"type":"text", "text":"Read the attached PDF. Return its verification code and the sum of its two values."}, doc]}]}
        print("PDF + text through real Rust HTTP/SSE", flush=True)
        first, _ = p.post(bp, "/v1/messages", request)
        (p.OUT / "first.sse").write_text(first, encoding="utf-8")
        assert "event: error" not in first and first.count("event: message_stop") == 1, first[-3000:]
        text = "".join(v["delta"]["text"] for line in first.splitlines() if line.startswith("data: ") for v in [json.loads(line[6:])] if v.get("type") == "content_block_delta" and v.get("delta", {}).get("type") == "text_delta")
        assert marker in text and "42" in text, text
        p.REPORT["checks"]["pdf_semantic_read_sse"] = True
        p.save()
        request["messages"].extend([{"role":"assistant", "content":text}, {"role":"user", "content":"Repeat the verification code from that PDF."}])
        request["stream"] = False
        print("PDF history continuation through JSON", flush=True)
        second, _ = p.post(bp, "/v1/messages", request)
        (p.OUT / "second.json").write_text(second, encoding="utf-8")
        assert marker in second and json.loads(second)["type"] == "message", second
        p.REPORT["checks"]["pdf_history_json"] = True
        request["metadata"]["session_id"] = "native-pdf-only"
        request["messages"] = [{"role":"user", "content":[doc]}]
        print("PDF-only native input", flush=True)
        third, _ = p.post(bp, "/v1/messages", request)
        (p.OUT / "pdf-only.json").write_text(third, encoding="utf-8")
        assert marker in third and json.loads(third)["type"] == "message", third
        p.REPORT["checks"]["pdf_only"] = True
        sent = [json.loads(line) for line in audit.read_text(encoding="utf-8").splitlines()]
        assert len(sent) == 3
        for row in [sent[0], sent[2]]:
            media = row["media"][0]
            assert media["mimeType"] == "application/pdf" and media["uri"] and media["inlineData"] == ""
        assert not sent[1].get("media") and sent[0]["cascadeId"] == sent[1]["cascadeId"]
        assert "FORBIDDEN_SYSTEM_MARKER" not in audit.read_text(encoding="utf-8")
        p.REPORT["checks"]["native_uri_and_no_attachment_replay"] = True
        p.save()
        print(json.dumps(p.REPORT["checks"]), flush=True)
    finally:
        if host and host.poll() is None:
            try:
                p.post(hp, "/shutdown", {})
                host.wait(timeout=30)
            except (OSError, subprocess.TimeoutExpired):
                host.terminate()
                host.wait(timeout=10)
        if bridge and bridge.poll() is None:
            bridge.terminate()
            bridge.wait(timeout=10)
        for log in logs:
            log.close()
        p.REPORT["host_exit"] = host.returncode if host else None
        p.save()


if __name__ == "__main__":
    main()
