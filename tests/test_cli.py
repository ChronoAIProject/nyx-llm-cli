import tempfile
import unittest
from unittest.mock import patch

from nyx_llm import cli


class UpdateTest(unittest.TestCase):
    def test_daily_updates_are_opt_in_and_retry_failures(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(
            "os.environ", {"NYX_LLM_STATE_DIR": root}
        ), patch.object(cli.config, "snapshot_existing"), patch.object(cli.install, "update") as update:
            cli.update_if_due("codex")
            update.assert_not_called()
            cli.save_policy("codex", {"enabled": True, "last_success": 0})
            update.side_effect = RuntimeError("offline")
            with self.assertRaises(RuntimeError):
                cli.update_if_due("codex")
            self.assertEqual(cli.policy("codex")["last_success"], 0)
            update.side_effect = None
            with patch.object(cli.time, "time", return_value=100000):
                cli.update_if_due("codex")
                cli.update_if_due("codex")
            self.assertEqual(update.call_count, 2)
            with patch.object(cli.time, "time", return_value=186400):
                cli.update_if_due("codex")
            self.assertEqual(update.call_count, 3)
