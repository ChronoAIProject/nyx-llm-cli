"""Container acceptance. Run one installed vendor binary through the product entry point."""

import http.server
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile
import threading
from urllib.parse import urlsplit

COMMAND = Path("/app/nyx-llm")
CASES = {
    "codex": ("gpt-5.4", "openai_responses", "responses", ["exec", "--skip-git-repo-check", "Reply OK"]),
    "claude": ("claude-sonnet-4-6", "anthropic_messages", "messages", ["-p", "Reply OK"]),
    "agy": ("gemini-2.5-flash", "", "models/gemini-2.5-flash:streamGenerateContent", ["-p", "Reply OK"]),
}


def verify(tool):
    if not Path("/.dockerenv").exists() or not COMMAND.exists() or Path.home() != Path("/home/tester"):
        raise RuntimeError("Run through scripts/docker-live-test.sh inside the test image")
    model, protocol, route, flags = CASES[tool]
    token = secrets.token_urlsafe(32)
    proxy = "/api/v1/proxy/connection-" + tool
    paths = []
    delivered = threading.Event()

    class Endpoint(http.server.BaseHTTPRequestHandler):
        def reply(self, status, value):
            body = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path == "/api/v1/keys":
                row = {"id": "chosen", "name": "Local fixture", "connected": True, "is_active": True,
                       "proxy_url": f"http://127.0.0.1:{self.server.server_port}{proxy}/{{path}}",
                       "credential_binding": "user", "status": "active",
                       "catalog_service_slug": "llm-google-ai" if tool == "agy" else tool,
                       "inference": {"wire_protocol": protocol, "model_list": False}}
                self.reply(200, {"keys": [row]})
            else:
                paths.append(("GET", urlsplit(self.path).path))
                self.reply(404, {})

        def do_POST(self):
            path = urlsplit(self.path).path
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or "{}")
            paths.append(("POST", path, body.get("model", "")))
            correct_model = body.get("model") == model if tool != "agy" else model in path
            if path == proxy + "/" + route and correct_model and self.headers.get("Authorization") == "Bearer " + token:
                delivered.set()
            self.reply(401, {"error": {"message": "Docker fixture received request", "type": "authentication_error"}})

        def log_message(self, *args):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Endpoint) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            with tempfile.TemporaryDirectory(prefix="vendor-request-") as work:
                env = dict(os.environ, NYXID_TOKEN=token, NYXID_BASE_URL=f"http://127.0.0.1:{server.server_port}",
                           CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1")
                subprocess.run([COMMAND, "configure", tool, "--service", "chosen", "--model", model],
                               cwd=work, env=env, check=True, timeout=15)
                with tempfile.TemporaryFile(mode="w+b") as log:
                    child = subprocess.Popen([COMMAND, "run", tool, *flags], cwd=work, env=env, stdin=subprocess.DEVNULL,
                                             stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
                    try:
                        for _ in range(120):
                            if delivered.wait(0.5) or child.poll() is not None:
                                break
                    finally:
                        try:
                            os.killpg(child.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        child.wait()
                    if not delivered.is_set():
                        log.seek(0)
                        tail = log.read().decode(errors="replace")[-4000:].replace(token, "[redacted]")
                        raise RuntimeError(f"{tool} did not send the selected model to {route}. Received {paths}.\n{tail}")
                    print(f"Real {tool} sent model {model} to {proxy}/{route} with NyxID authentication", flush=True)
        finally:
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    verify(sys.argv[1])
