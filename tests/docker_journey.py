"""Exercise the shipped launcher against container-local vendor and NyxID fixtures."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
TOKEN = "offline-smoke-token"
TOOLS = ("codex", "claude", "agy")


class NyxIDFixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get("Authorization") != f"Bearer {TOKEN}":
            self.send_error(401)
            return
        if self.path == "/api/v1/keys":
            rows = []
            for suffix in ("a", "b"):
                service_id = f"anthropic-{suffix}"
                rows.append({
                    "id": service_id, "name": service_id, "is_active": True,
                    "connected": True, "catalog_service_slug": "llm-anthropic",
                    "connection_status": "active",
                    "proxy_url": f"http://127.0.0.1:{self.server.server_port}/api/v1/proxy/{service_id}/{{path}}",
                    "inference": {"wire_protocol": "anthropic_messages", "model_list": True},
                })
            payload = {"keys": rows}
        elif self.path in ("/api/v1/proxy/anthropic-a/models", "/api/v1/proxy/anthropic-b/models"):
            payload = {"data": [{"id": "fixture-sonnet"}]}
        else:
            self.send_error(404)
            return
        data = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def journey(home, port):
    binaries = home / ".local/bin"
    binaries.mkdir(parents=True)
    # Limit PATH to the mocks plus the few system utilities they use.
    for name, target in {
        "curl": FIXTURES / "curl", "python3": Path(sys.executable),
        "sh": Path("/bin/sh"), "env": Path("/usr/bin/env"), "cp": Path("/bin/cp"),
        "bash": Path("/bin/bash"),
    }.items():
        (binaries / name).symlink_to(target)
    env = {
        "HOME": str(home), "PATH": str(binaries), "NYX_FIXTURES": str(FIXTURES),
        "NYXID_TOKEN": TOKEN, "NYXID_BASE_URL": f"http://127.0.0.1:{port}",
        "PYTHONDONTWRITEBYTECODE": "1", "LANG": "C.UTF-8",
    }

    def run(*args):
        p = subprocess.run([str(ROOT / "nyx-llm"), *args], env=env, capture_output=True,
                           text=True, stdin=subprocess.DEVNULL, timeout=20)
        if p.returncode:
            raise RuntimeError(f"{args} failed ({p.returncode}): {p.stdout} {p.stderr}")
        return p.stdout

    config = home / ".claude/settings.json"
    config.parent.mkdir()
    original = b'{ "env": { "MY_SETTING": "preserve" } }\n'
    config.write_bytes(original)
    run("status")
    for tool in TOOLS:
        run("install", tool)
        run("install", tool)
        run("update", tool)
    calls = (home / "calls").read_text().splitlines()
    assert calls == [f"{op}-{tool}" for tool in TOOLS for op in ("install", "update")], calls

    def configure(service):
        run("configure", "claude", "--service", service, "--model", "fixture-sonnet")

    assert "anthropic-a" in run("services", "claude")
    configure("anthropic-a")
    managed = config.read_bytes()
    assert b"anthropic-a" in managed and b"preserve" in managed and b"last_updated" in managed
    assert TOKEN.encode() not in managed
    history = run("history", "claude")
    configure("anthropic-a")
    assert managed == config.read_bytes()
    assert run("history", "claude") == history
    configure("anthropic-b")
    assert b"anthropic-b" in config.read_bytes()
    # Read the original snapshot ID from the product's persisted history.
    sys.path.insert(0, str(ROOT))
    from nyx_llm import config as storage
    from unittest.mock import patch
    with patch.dict(os.environ, env, clear=True):
        snapshot = next(row for row in storage.history("claude")
                        if Path(row["path"]).read_bytes() == original)
    run("restore", "claude", snapshot["snapshot_id"])
    assert config.read_bytes() == original
    print("Passed: install twice and update ×3, discover, select A, reapply A, switch to B, restore original bytes.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        with ThreadingHTTPServer(("127.0.0.1", 0), NyxIDFixture) as server:
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            try:
                journey(Path(directory), server.server_port)
            finally:
                server.shutdown()
                thread.join()
