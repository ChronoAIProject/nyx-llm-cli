import json
import http.server
import threading
import urllib.request
import urllib.error
import tomllib
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from nyx_llm import config


class ConfigTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name) / "home"
        self.state = Path(self.tmp.name) / "state"
        self.home.mkdir()
        self.env = patch.dict(os.environ, {"HOME": str(self.home), "NYX_LLM_STATE_DIR": str(self.state)}, clear=True)
        self.env.start()

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def test_claude_backup_is_deduplicated_and_metadata_is_timestamped(self):
        path = self.home / ".claude" / "settings.json"
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps({"theme": "dark", "env": {"KEEP": "yes"}}), encoding="utf-8")
        first = config.apply("claude", "https://id.example/proxy/claude", "claude-sonnet")
        self.assertTrue(first["changed"])
        self.assertIsNotNone(first["backup"])
        data = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual(data["env"]["KEEP"], "yes")
        self.assertEqual(data["env"]["ANTHROPIC_BASE_URL"], "https://id.example/proxy/claude")
        self.assertNotIn("ANTHROPIC_AUTH_TOKEN", data["env"])
        self.assertRegex(data["nyx_llm_cli"]["last_updated"], r"Z$")
        second = config.apply("claude", "https://id.example/proxy/claude", "claude-sonnet")
        self.assertFalse(second["changed"])
        self.assertEqual(len(config.history("claude")), 1)

    def test_codex_preserves_existing_content_and_updates_provider(self):
        path = self.home / ".codex" / "config.toml"
        path.parent.mkdir(parents=True)
        path.write_text('approval_policy = "on-request"\n', encoding="utf-8")
        config.apply("codex", "https://id.example/proxy/openai", "gpt-5")
        text = path.read_text(encoding="utf-8")
        self.assertIn('approval_policy = "on-request"', text)
        self.assertIn('model_provider = "nyxid"', text)
        self.assertIn('base_url = "https://id.example/proxy/openai"', text)
        self.assertIn('env_key = "NYXID_TOKEN"', text)
        config.apply("codex", "https://id.example/proxy/openai", "gpt-5")
        self.assertEqual(len(config.history("codex")), 1)

    def test_restore_backs_up_current_file(self):
        path = self.home / ".claude" / "settings.json"
        path.parent.mkdir(parents=True)
        path.write_text('{"old": true}\n', encoding="utf-8")
        result = config.apply("claude", "https://one.example", "m1")
        snapshot_id = result["backup"]["snapshot_id"]
        path.write_text('{"new": true}\n', encoding="utf-8")
        restored = config.restore("claude", snapshot_id)
        self.assertEqual(json.loads(path.read_text(encoding="utf-8")), {"old": True})
        self.assertIsNotNone(restored["backup"])
        self.assertEqual(len(config.history("claude")), 2)

    def test_summary_does_not_expose_token(self):
        path = self.home / ".gemini" / "antigravity-cli" / "settings.json"
        path.parent.mkdir(parents=True)
        path.write_text('{"modelProvider":"gemini","customModelsConfig":{"customModels":{}}}\n', encoding="utf-8")
        config.apply("agy", "https://id.example/api/v1beta", "gemini-2.5")
        self.assertEqual(config.summary("agy")["base_url"], "https://id.example/api/v1beta")
        self.assertNotIn("token", json.dumps(config.summary("agy")).lower())

    def test_agy_uses_schema_compliant_custom_model_map(self):
        config.apply("agy", "https://id.example/api/v1beta", "gemini-2.5")
        data = json.loads(config.config_path("agy").read_text(encoding="utf-8"))
        self.assertEqual(data["customModelsConfig"]["customModels"]["gemini-2.5"], {
            "modelName": "gemini-api://https://id.example/api/v1beta/models/gemini-2.5",
            "label": "NyxID · gemini-2.5",
        })

    def test_managed_snapshots_deduplicate_after_switching_back(self):
        with patch.object(config, "_now", side_effect=lambda: stamp[0]):
            for index, name in enumerate(("a", "b", "a", "b")):
                stamp = [f"2026-01-01T00:00:0{index}Z"]
                config.apply("codex", f"https://id.example/proxy/{name}", name)
            self.assertEqual(len(config.history("codex")), 2)

    def test_existing_multi_table_toml_stays_valid(self):
        path = config.config_path("codex")
        path.parent.mkdir(parents=True)
        path.write_text('[model_providers.nyxid]\nname="custom"\n[projects.demo]\ntrust_level="trusted"\n')
        config.apply("codex", "https://id.example/proxy", "m")
        self.assertFalse(config.apply("codex", "https://id.example/proxy", "m")["changed"])
        self.assertEqual(tomllib.loads(path.read_text())["projects"], {"demo": {"trust_level": "trusted"}})

    @patch("nyx_llm.config.Installer.executable", return_value="/mock/agy")
    @patch("nyx_llm.config.subprocess.call", return_value=7)
    def test_restored_launch_uses_user_config(self, call, executable):
        path = config.config_path("agy")
        path.parent.mkdir(parents=True)
        path.write_text('{"modelProvider":"google"}')
        original = config.apply("agy", "https://id.example/conn", "m")["backup"]
        config.restore("agy", original["snapshot_id"])
        with patch.dict(os.environ, {"NYXID_TOKEN": "real"}):
            self.assertEqual(config.launch("agy", ["--help"]), 7)
        self.assertEqual(call.call_args.args, (["/mock/agy", "--help"],))
        self.assertNotIn("NYXID_TOKEN", call.call_args.kwargs["env"])
        self.assertNotIn("GEMINI_API_KEY", call.call_args.kwargs["env"])

    @patch("nyx_llm.config.Installer.executable", side_effect=lambda tool: "/mock/" + tool)
    def test_client_launch_translates_credentials_paths_and_streams(self, executable):
        for tool in ("agy", "claude"):
            with self.subTest(tool=tool):
                self.exercise_launch(tool)

    def exercise_launch(self, tool):
        observed = []
        got_first = threading.Event()
        class Upstream(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                observed.append((self.path, self.headers, self.rfile.read(int(self.headers["Content-Length"]))))
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                self.wfile.write(b"data: first\n")
                self.wfile.flush()
                if got_first.wait(2):
                    self.wfile.write(b"data: second\n")
            def log_message(self, *args):
                pass

        def client(args, env):
            if tool == "agy":
                url, key = env["GOOGLE_GEMINI_BASE_URL"], env["GEMINI_API_KEY"]
                path, header = "/v1beta/models/m:streamGenerateContent", {"x-goog-api-key": key}
                self.assertIn("--model", args)
            else:
                effective = json.loads(args[args.index("--settings") + 1])["env"]
                url, key = effective["ANTHROPIC_BASE_URL"], effective["ANTHROPIC_AUTH_TOKEN"]
                path, header = "/v1/messages", {"Authorization": "Bearer " + key}
            self.assertNotEqual(key, "real-token")
            self.assertNotIn("NYXID_TOKEN", env)
            with self.assertRaises(urllib.error.HTTPError) as error:
                urllib.request.urlopen(url + path, timeout=3)
            self.assertEqual(error.exception.code, 403)
            request = urllib.request.Request(url + path + "?alt=sse", headers=header, data=b"request")
            with urllib.request.urlopen(request, timeout=3) as stream:
                self.assertEqual(stream.readline(), b"data: first\n")
                got_first.set()
                self.assertEqual(stream.read(), b"data: second\n")
            return 8

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Upstream) as server:
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                config.apply(tool, f"http://127.0.0.1:{server.server_port}/conn", "m")
                with patch.dict(os.environ, {"NYXID_TOKEN": "real-token", "NYXID_BASE_URL": "https://wrong.example"}):
                    with patch("nyx_llm.config.subprocess.call", side_effect=client):
                        self.assertEqual(config.launch(tool), 8)
            finally:
                server.shutdown()
                worker.join()
        self.assertEqual(len(observed), 1)
        path, headers, data = observed[0]
        expected = "/conn/models/m:streamGenerateContent" if tool == "agy" else "/conn/messages"
        self.assertEqual(path, expected + "?alt=sse")
        self.assertEqual(headers.get("Authorization"), "Bearer real-token")
        self.assertIsNone(headers.get("x-goog-api-key"))
        self.assertEqual(data, b"request")
        self.assertNotIn("real-token", config.config_path(tool).read_text())


if __name__ == "__main__":
    unittest.main()
