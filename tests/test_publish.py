"""Verify that a draft is resumable and public release assets are immutable."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


FILES = ("install.sh", "nyx-llm-linux-arm64", "nyx-llm-linux-x86_64", "nyx-llm-macos-arm64")
SCRIPT = Path(__file__).resolve().parents[1] / "packaging/publish.sh"


def gh(args):
    remote = Path(os.environ["REMOTE"])
    state = remote / "state"
    if args[0] == "api":
        if "/commits/" in args[1]:
            print("expected-commit")
        elif state.exists():
            print(os.environ["TAG"] + "\t" + state.read_text())
        return 0
    operation = args[1]
    if operation == "create":
        state.write_text("true")
    elif operation == "upload":
        assert state.read_text() == "true"
        for path in args[4:]:
            shutil.copyfile(path, remote / path)
            if os.environ.get("INTERRUPT"):
                return 1
    elif operation == "download":
        dest = Path(args[args.index("--dir") + 1])
        for path in remote.iterdir():
            if path != state:
                shutil.copyfile(path, dest / path.name)
    elif operation == "view":
        if "isDraft" in args:
            print(state.read_text())
        else:
            print("\n".join(p.name for p in remote.iterdir() if p != state))
    elif operation == "edit":
        assert state.read_text() == "true"
        assert ("--prerelease" in args) == ("-rc." in os.environ["TAG"])
        assert ("--latest=false" in args) == ("-rc." in os.environ["TAG"])
        state.write_text("false")
    else:
        raise ValueError(operation)
    return 0


class Publish(unittest.TestCase):
    def test_resume_draft_then_verify_public_bytes(self):
        for tag in ("v1.0.0", "v1.0.1-rc.1"):
            with self.subTest(tag=tag):
                self.verify_publish(tag)

    def verify_publish(self, tag):
        with tempfile.TemporaryDirectory() as trial:
            root = Path(trial)
            remote = root / "remote"
            remote.mkdir()
            bundle = root / "bundle"
            bundle.mkdir()
            tool = root / "gh"
            tool.write_text("#!/usr/bin/env python3\n" + Path(__file__).read_text())
            tool.chmod(0o755)
            for name in FILES:
                (bundle / name).write_text("assembled " + name)
            (bundle / "SHA256SUMS").write_text("".join(
                f"{hashlib.sha256((bundle/name).read_bytes()).hexdigest()}  {name}\n"
                for name in FILES))
            env = dict(os.environ, REMOTE=str(remote), GH_REPO="owner/project", TAG=tag,
                       PATH=str(root) + os.pathsep + os.environ["PATH"])
            def publish(**settings):
                return subprocess.run(["bash", str(SCRIPT), tag, "expected-commit"],
                                      cwd=bundle, env=dict(env, **settings), capture_output=True)
            self.assertNotEqual(publish(INTERRUPT="1").returncode, 0)
            self.assertEqual((remote / "state").read_text(), "true")
            retry = publish()
            self.assertEqual(retry.returncode, 0, retry.stderr)
            self.assertEqual((remote / "state").read_text(), "false")
            self.assertEqual(publish().returncode, 0)
            (remote / "install.sh").write_text("different public file")
            self.assertNotEqual(publish().returncode, 0)
            self.assertEqual((remote / "install.sh").read_text(), "different public file")


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "gh":
        sys.exit(gh(sys.argv[1:]))
    unittest.main()
