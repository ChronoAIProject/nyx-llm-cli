"""Stream provider requests from one local CLI to its selected NyxID connection."""

from __future__ import annotations

import http.client
import http.server
import secrets
import threading
from contextlib import contextmanager
from urllib.parse import parse_qsl, urlencode, urlsplit


@contextmanager
def local_endpoint(base_url: str, token: str, tool: str):
    """The child receives a one-session key. Only the relay holds the NyxID key."""
    upstream = urlsplit(base_url)
    credential = secrets.token_urlsafe(32)
    prefix = "/v1/" if tool == "claude" else "/v1beta/"
    connection = http.client.HTTPSConnection if upstream.scheme == "https" else http.client.HTTPConnection

    class Handler(http.server.BaseHTTPRequestHandler):
        # EOF frames responses of unknown length, including live event streams.
        protocol_version = "HTTP/1.0"

        def forward(self):
            request = urlsplit(self.path)
            query = parse_qsl(request.query, keep_blank_values=True)
            presented = self.headers.get("x-goog-api-key") or self.headers.get("x-api-key")
            if not presented:
                presented = self.headers.get("Authorization", "").removeprefix("Bearer ")
            if not presented and tool == "agy":
                presented = dict(query).get("key", "")
            if not secrets.compare_digest(presented.encode(), credential.encode()):
                self.send_error(403)
                return
            if not request.path.startswith(prefix) or any(p == ".." for p in request.path.split("/")):
                self.send_error(404)
                return
            if self.headers.get("Transfer-Encoding"):
                self.send_error(411)
                return
            try:
                length = int(self.headers.get("Content-Length", 0))
                if length < 0:
                    raise ValueError
            except ValueError:
                self.send_error(400)
                return
            relative_path = request.path[len(prefix):]
            target = upstream.path.rstrip("/") + "/" + relative_path
            params = urlencode([(k, v) for k, v in query if k != "key"])
            if params:
                target += "?" + params
            credentials = {"authorization", "x-goog-api-key", "x-api-key", "cookie", "proxy-authorization"}
            hop = {"host", "connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade"}
            headers = {k: v for k, v in self.headers.items() if k.lower() not in credentials | hop}
            headers["Authorization"] = f"Bearer {token}"
            conn = connection(upstream.hostname, upstream.port, timeout=300)
            started = False
            try:
                conn.request(self.command, target, self.rfile.read(length), headers)
                with conn.getresponse() as response:
                    # Never send a client, even carrying the session key, to a redirected origin.
                    if 300 <= response.status < 400:
                        self.send_error(502, "NyxID redirected the request")
                        return
                    self.send_response(response.status)
                    for key, value in response.getheaders():
                        if key.lower() not in hop:
                            self.send_header(key, value)
                    self.end_headers()
                    started = True
                    while chunk := response.read1(64 * 1024):
                        self.wfile.write(chunk)
                        self.wfile.flush()
            except (OSError, http.client.HTTPException):
                if not started:
                    self.send_error(502, "NyxID connection failed")
            finally:
                conn.close()

        do_GET = do_POST = forward

        def log_message(self, *args):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", credential
        finally:
            server.shutdown()
            worker.join()
