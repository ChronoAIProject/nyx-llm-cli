#!/usr/bin/env python3
"""Exercise the public installer and installed command with local release fixtures."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"
RELEASES = "https://github.com/ChronoAIProject/nyx-llm-cli/releases"


def fake_curl(args):
    url, = [arg for arg in args if arg.startswith("https://")]
    with open(os.environ["REQUESTS"], "a") as log:
        print(url, file=log)
    if os.environ.get("OFFLINE"):
        return 7
    if url == f"{RELEASES}/latest":
        print(f"{RELEASES}/tag/{os.environ['LATEST']}", end="")
        return 0
    prefix = f"{RELEASES}/download/"
    if not url.startswith(prefix):
        return 22
    release, name = url[len(prefix):].split("/")
    source = Path(os.environ["FIXTURES"]) / release / name
    if not source.is_file():
        return 22
    for flag in ("-o", "--output"):
        if flag in args:
            shutil.copyfile(source, args[args.index(flag) + 1])
            return 0
    sys.stdout.buffer.write(source.read_bytes())
    return 0


class NativeInstall(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        root = Path(self.temp.name)
        self.home = root / "user with spaces"
        self.home.mkdir()
        self.launcher = self.home / ".local/bin/nyx-llm"
        self.requests = root / "requests"
        self.requests.touch()
        self.fixtures = root / "releases"
        mocks = root / "mock-bin"
        mocks.mkdir()
        for command in ("curl", "uname"):
            program = mocks / command
            shutil.copyfile(__file__, program)
            program.chmod(0o755)
        self.env = dict(HOME=str(self.home), PATH=f"{mocks}:/usr/bin:/bin",
                        LATEST="v1.0.0", SYSTEM="Linux", ARCH="x86_64",
                        FIXTURES=str(self.fixtures), REQUESTS=str(self.requests))

    def release(self, version, asset="nyx-llm-linux-x86_64"):
        directory = self.fixtures / f"v{version}"
        directory.mkdir(parents=True)
        payload = directory / asset
        payload.write_text(
            "#!/usr/bin/env python3\nimport sys, json\n"
            f"print('nyx-llm {version}' if sys.argv[1:] == ['--version'] else json.dumps(sys.argv[1:]))\n"
        )
        script = directory / "install.sh"
        shutil.copyfile(INSTALLER, script)
        (directory / "SHA256SUMS").write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
            for p in (payload, script)
        ))
        return payload

    def invoke(self, *args, stdin=None, success=True):
        result = subprocess.run(args, input=stdin, text=True, env=self.env,
                                cwd=self.home, capture_output=True, timeout=15)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result.stdout.strip()

    def install(self, success=True):
        self.invoke("sh", stdin=INSTALLER.read_text(), success=success)

    def expire(self):
        (self.home / ".local/share/nyx-llm-cli/native/last-check").write_text("1\n")

    def test_install_reinstall_manual_update(self):
        self.release("1.0.0")
        self.install()
        self.install()
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
        args = ["run", "codex", "argument with spaces", ""]
        self.assertEqual(json.loads(self.invoke(self.launcher, *args)), args)
        self.env["LATEST"] = "v1.1.0"
        self.release("1.1.0")
        self.assertEqual(json.loads(self.invoke(self.launcher, "update", "codex")), ["update", "codex"])
        self.invoke(self.launcher, "update")
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.1.0")

    def test_reinstallation_repairs_a_damaged_executable_launcher(self):
        self.release("1.0.0")
        self.install()
        self.launcher.resolve().write_text("#!/bin/sh\nexit 73\n")
        self.install()
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
        self.assertEqual(self.launcher.resolve().read_bytes(), INSTALLER.read_bytes())

    def test_failed_activation_keeps_the_previous_pair_and_can_retry(self):
        self.release("1.0.0")
        self.install()
        original = self.launcher.resolve().read_bytes()
        self.release("1.1.0")
        self.env["LATEST"] = "v1.1.0"
        self.env["FAIL_ACTIVATION"] = "1"
        mock = Path(self.env["PATH"].split(":")[0]) / "mv"
        shutil.copyfile(__file__, mock)
        mock.chmod(0o755)
        self.invoke(self.launcher, "update", success=False)
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
        self.assertEqual(self.launcher.resolve().read_bytes(), original)
        del self.env["FAIL_ACTIVATION"]
        self.invoke(self.launcher, "update")
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.1.0")

    def test_flat_installation_from_an_older_updater_can_launch_and_upgrade(self):
        payload = self.release("1.0.0")
        root = self.home / ".local/share/nyx-llm-cli/native"
        root.mkdir(parents=True)
        for src, dest in [(payload, root / "nyx-llm"), (INSTALLER, root / "launcher")]:
            shutil.copyfile(src, dest)
            dest.chmod(0o700)
        (root / "update.lock").touch()
        self.launcher.parent.mkdir(parents=True)
        self.launcher.symlink_to(root / "launcher")
        self.env["NYX_LLM_NO_UPDATE"] = "1"
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
        self.release("1.1.0")
        self.env["LATEST"] = "v1.1.0"
        self.invoke(self.launcher, "update")
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.1.0")

    def test_platforms_and_unsupported_architecture(self):
        for system, arch, name, version in [
            ("Linux", "aarch64", "nyx-llm-linux-arm64", "1.0.0"),
            ("Darwin", "arm64", "nyx-llm-macos-arm64", "1.0.1"),
        ]:
            with self.subTest(system=system):
                self.env.update(SYSTEM=system, ARCH=arch, LATEST=f"v{version}")
                self.release(version, name)
                self.install()
                self.assertIn(f"{RELEASES}/download/v{version}/{name}",
                              self.requests.read_text().splitlines())
                self.assertEqual(self.invoke(self.launcher, "--version"), f"nyx-llm {version}")
        self.env.update(SYSTEM="Linux", ARCH="s390x")
        self.install(success=False)

    def test_due_check_disabled_and_automatic_upgrade(self):
        self.release("1.0.0")
        self.install()
        self.release("1.1.0")
        self.env["LATEST"] = "v1.1.0"
        self.requests.write_text("")
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
        self.expire()
        self.env["NYX_LLM_NO_UPDATE"] = "1"
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
        self.assertEqual(self.requests.read_text(), "")
        del self.env["NYX_LLM_NO_UPDATE"]
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.1.0")

    def test_corrupt_or_unavailable_release_retains_working_version(self):
        self.release("1.0.0")
        self.install()
        payload = self.release("2.0.0")
        self.env["LATEST"] = "v2.0.0"
        for changed in (payload, payload.with_name("install.sh")):
            with self.subTest(asset=changed.name):
                # Each asset remains executable. Only its checksum differs.
                original = changed.read_bytes()
                changed.write_bytes(original + b"\n# corrupted\n")
                self.invoke(self.launcher, "self-update", success=False)
                self.expire()
                self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")
                changed.write_bytes(original)
        self.env["OFFLINE"] = "1"
        self.expire()
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")

    def test_preserves_existing_command(self):
        self.release("1.0.0")
        self.launcher.parent.mkdir(parents=True)
        self.launcher.write_text("existing local CLI\n")
        self.launcher.chmod(0o755)
        self.install(success=False)
        self.assertEqual(self.launcher.read_text(), "existing local CLI\n")


if __name__ == "__main__":
    command = Path(sys.argv[0]).name
    if command == "mv":
        source = Path(sys.argv[-2])
        dest = Path(sys.argv[-1])
        if os.environ.get("FAIL_ACTIVATION") and (
                source.name == "current" or dest.name == "launcher"):
            sys.exit(74)
        os.replace(source, dest / source.name if dest.is_dir() else dest)
        sys.exit(0)
    if command == "curl":
        sys.exit(fake_curl(sys.argv[1:]))
    if command == "uname":
        print({"-s": os.environ["SYSTEM"], "-m": os.environ["ARCH"]}[sys.argv[1]])
    else:
        unittest.main()
