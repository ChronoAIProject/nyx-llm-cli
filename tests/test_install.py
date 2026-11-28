from __future__ import annotations

import os
import tempfile
import unittest
from pathlib import Path
from subprocess import CompletedProcess

from nyx_llm.install import InstallError, Installer


class FakeRunner:
    def __init__(self, home: Path) -> None:
        self.home = home
        self.calls: list[tuple[list[str], dict]] = []

    def __call__(self, command, **kwargs):
        command = list(command)
        self.calls.append((command, kwargs))
        if "--output" in command:
            output = Path(command[command.index("--output") + 1])
            output.write_text("#!/bin/sh\n", encoding="utf-8")
        elif "--output-document" in command:
            output = Path(command[command.index("--output-document") + 1])
            output.write_text("#!/bin/sh\n", encoding="utf-8")
        elif len(command) >= 2 and Path(command[0]).name in {"sh", "bash"}:
            target = self.home / ".local" / "bin" / Path(command[1]).name.removesuffix("-install.sh")
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("#!/bin/sh\n", encoding="utf-8")
            target.chmod(0o755)
        return CompletedProcess(command, 0, "", "")


class InstallerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tempdir = tempfile.TemporaryDirectory()
        self.home = Path(self.tempdir.name)
        self.runner = FakeRunner(self.home)

        def which(name: str) -> str | None:
            if name in {"curl", "wget"}:
                return f"/usr/bin/{name}"
            candidate = self.home / ".local" / "bin" / name
            return str(candidate) if candidate.exists() else None

        self.installer = Installer(runner=self.runner, which=which, home=self.home, environ={"PATH": os.environ["PATH"]})

    def tearDown(self) -> None:
        self.tempdir.cleanup()

    def test_install_downloads_official_script_and_sets_noninteractive_codex(self) -> None:
        self.assertTrue(self.installer.install("codex"))
        download, download_kwargs = self.runner.calls[0]
        self.assertIn("https://chatgpt.com/codex/install.sh", download)
        self.assertEqual(download_kwargs["cwd"], "/")
        run, run_kwargs = self.runner.calls[1]
        self.assertEqual(run[:2], ["sh", run[1]])
        self.assertEqual(run_kwargs["env"]["CODEX_NON_INTERACTIVE"], "1")
        self.assertTrue(self.installer.installed("codex"))

    def test_install_is_idempotent(self) -> None:
        self.assertTrue(self.installer.install("claude"))
        calls = len(self.runner.calls)
        self.assertFalse(self.installer.install("claude"))
        self.assertEqual(len(self.runner.calls), calls)

    def test_all_installers_use_official_urls(self) -> None:
        for tool, url in {
            "codex": "https://chatgpt.com/codex/install.sh",
            "claude": "https://claude.ai/install.sh",
            "agy": "https://antigravity.google/cli/install.sh",
        }.items():
            with self.subTest(tool=tool):
                self.assertTrue(self.installer.install(tool))
                self.assertIn(url, self.runner.calls[-2][0])

    def test_update_calls_installed_tool_update(self) -> None:
        self.installer.install("agy")
        self.installer.update("agy")
        command, kwargs = self.runner.calls[-1]
        self.assertEqual(command[-1], "update")
        self.assertEqual(kwargs["cwd"], "/")
        self.assertIsNotNone(kwargs["stdin"])

    def test_update_requires_installation(self) -> None:
        with self.assertRaises(InstallError):
            self.installer.update("codex")

    def test_unknown_tool_is_rejected(self) -> None:
        with self.assertRaises(InstallError):
            self.installer.installed("unknown")


if __name__ == "__main__":
    unittest.main()
