#!/usr/bin/env python3
"""Exercise the public installer and installed command with local release fixtures."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import shutil
import subprocess
import sys
import tempfile
import termios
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
        self.native = self.home / ".local/share/nyx-llm-cli/native"
        self.private = self.native / "launcher"
        self.requests = root / "requests"
        self.requests.touch()
        self.fixtures = root / "releases"
        self.mocks = root / "mock-bin"
        self.mocks.mkdir()
        for command in ("curl", "uname"):
            self.mock_command(command)
        self.env = dict(HOME=str(self.home), PATH=f"{self.mocks}:/usr/bin:/bin",
                        LATEST="v1.0.0", SYSTEM="Linux", ARCH="x86_64",
                        FIXTURES=str(self.fixtures), REQUESTS=str(self.requests))

    def mock_command(self, command):
        program = self.mocks / command
        shutil.copyfile(__file__, program)
        program.chmod(0o755)

    def release(self, version, asset="nyx-llm-linux-x86_64"):
        directory = self.fixtures / f"v{version}"
        directory.mkdir(parents=True)
        payload = directory / asset
        payload.write_text(
            "#!/usr/bin/env python3\nimport fcntl, os, sys, json\n"
            "if sys.argv[1:] == ['start'] and 'WIZARD' in os.environ:\n"
            "    assert all(os.isatty(fd) for fd in (0, 1, 2))\n"
            "    with open(os.environ['WIZARD']) as lock:\n"
            "        fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)\n"
            "    print('wizard received', input())\n"
            "    sys.exit(int(os.environ.get('WIZARD_EXIT', '0')))\n"
            f"print('nyx-llm {version}' if sys.argv[1:] == ['--version'] else json.dumps(sys.argv[1:]))\n"
        )
        script = directory / "install.sh"
        shutil.copyfile(INSTALLER, script)
        if "-rc." in version:
            script.write_text(script.read_text().replace("\npreview=\n", f"\npreview=v{version}\n"))
        (directory / "SHA256SUMS").write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
            for p in (payload, script)
        ))
        return payload

    def invoke(self, *args, stdin=None, success=True):
        result = subprocess.run(args, input=stdin, text=True, env=self.env, start_new_session=True,
                                cwd=self.home, capture_output=True, timeout=15)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result.stdout.strip()

    def install(self, success=True):
        return self.invoke("sh", stdin=INSTALLER.read_text(), success=success)

    def interactive(self, answers, shell="/bin/bash", status=0):
        # sh consumes the release script on stdin. Only the controlling terminal
        # receives the answers, just like the public curl | sh command.
        def attach_tty():
            os.setsid()
            fcntl.ioctl(2, termios.TIOCSCTTY, 0)

        master, slave = pty.openpty()
        try:
            os.write(master, answers.encode())
            result = subprocess.run(
                ["sh"], input=INSTALLER.read_bytes(), cwd=self.home, stdout=subprocess.PIPE,
                stderr=slave, preexec_fn=attach_tty, timeout=15,
                env=dict(self.env, SHELL=shell, WIZARD=str(self.native / "update.lock")),
            )
            os.set_blocking(master, False)
            terminal = os.read(master, 65536).decode()
        finally:
            os.close(slave)
            os.close(master)
        output = terminal + result.stdout.decode()
        self.assertEqual(result.returncode, status, output)
        return output

    def expire(self):
        (self.native / "last-check").write_text("1\n")

    def test_private_install_opens_wizard_on_tty_after_unlock(self):
        self.release("1.0.0")
        self.env["WIZARD_EXIT"] = "23"
        output = self.interactive("n\ny\nmy project\n", status=23)
        self.assertIn("wizard received my project", output)
        self.assertFalse(self.launcher.parent.exists())
        self.assertFalse((self.home / ".bashrc").exists())
        self.assertEqual(self.invoke(self.private, "--version"), "nyx-llm 1.0.0")
        self.release("1.1.0")
        self.env["LATEST"] = "v1.1.0"
        self.expire()
        self.assertEqual(self.invoke(self.private, "--version"), "nyx-llm 1.1.0")
        self.assertFalse(self.launcher.exists())

    def test_private_install_skips_public_conflict_and_prints_command(self):
        self.release("1.0.0")
        self.launcher.parent.mkdir(parents=True)
        self.launcher.write_text("another CLI")
        output = self.interactive("no\nno\n")
        self.assertIn("native/launcher start", output)
        self.assertEqual(self.launcher.read_text(), "another CLI")
        self.assertEqual(json.loads(self.invoke(self.private, "start")), ["start"])

    def test_bash_uninstall_preserves_edits_and_login_profile(self):
        self.release("1.0.0")
        bashrc = self.home / ".bashrc"
        profile = self.home / ".bash_profile"
        bashrc.write_bytes(b"existing text without newline")
        bashrc.chmod(0o640)
        profile.write_bytes(b"# preferred login file\n")
        output = self.interactive("yes\nno\n")
        self.assertIn("nyx-llm start", output)
        self.assertIn("uninstall", output)
        self.assertTrue(self.launcher.is_symlink())
        self.assertFalse((self.home / ".profile").exists())
        installed = bashrc.read_bytes()
        self.assertIn(b"$HOME/.local/bin", installed)
        self.assertIn(b"$HOME/.local/bin", profile.read_bytes())
        # Exercise the generated shell fragment twice, as a login profile
        # sourcing .bashrc would, without running either user's actual shell.
        fragment = installed[len(b"existing text without newline"):].decode()
        result = self.invoke("sh", stdin=fragment * 2 + 'printf "%s" "$PATH"\n')
        self.assertEqual(result, f"{self.env['PATH']}:{self.launcher.parent}")
        self.interactive("y\nn\n")
        self.assertEqual(bashrc.read_bytes(), installed)
        bashrc.write_bytes(b"# user prefix\n" + installed + b"\n# user suffix")
        data = self.native.parent / "settings"
        data.write_text("keep")
        self.env["OFFLINE"] = "1"
        self.requests.write_text("")
        self.expire()
        self.invoke(self.launcher, "uninstall")
        self.assertEqual(self.requests.read_text(), "")
        self.assertFalse(self.launcher.is_symlink())
        self.assertEqual(bashrc.read_bytes(), b"# user prefix\nexisting text without newline\n# user suffix")
        self.assertEqual(bashrc.stat().st_mode & 0o777, 0o640)
        self.assertEqual(profile.read_bytes(), b"# preferred login file\n")
        self.assertEqual(data.read_text(), "keep")
        self.invoke(self.private, "uninstall")

    def test_zsh_install_open_and_restore_missing_rc(self):
        self.release("1.0.0", "nyx-llm-macos-arm64")
        self.env.update(SYSTEM="Darwin", ARCH="arm64")
        output = self.interactive("y\ny\nfolder\n", "/bin/zsh")
        self.assertIn("wizard received folder", output)
        rc = self.home / ".zshrc"
        self.assertIn("$HOME/.local/bin", rc.read_text())
        self.assertFalse((self.home / ".bashrc").exists())
        self.invoke(self.launcher, "uninstall")
        self.assertFalse(rc.exists())

    def test_noninteractive_and_existing_path_leave_profiles_alone(self):
        self.release("1.0.0")
        self.env["SHELL"] = "/bin/bash"
        rc = self.home / ".bashrc"
        rc.write_text("# user\n")
        self.invoke("sh", INSTALLER)
        self.assertTrue(self.launcher.is_symlink())
        self.assertEqual(rc.read_text(), "# user\n")
        self.env["PATH"] += f":{self.launcher.parent}"
        self.interactive("y\nn\n")
        self.invoke(self.launcher, "uninstall")
        self.assertEqual(rc.read_text(), "# user\n")
        self.assertFalse((self.home / ".profile").exists())

    def test_changed_path_or_replaced_command_is_never_overwritten(self):
        self.release("1.0.0")
        self.interactive("y\nn\n", "/bin/zsh")
        rc = self.home / ".zshrc"
        edited = rc.read_text().replace(".local/bin", "other/bin")
        rc.write_text(edited)
        self.interactive("y\nn\n", "/bin/zsh", status=1)
        self.assertEqual(rc.read_text(), edited)
        self.invoke(self.launcher, "uninstall", success=False)
        self.assertEqual(rc.read_text(), edited)
        self.launcher.unlink()
        self.launcher.symlink_to("user-link")
        self.invoke(self.private, "uninstall", success=False)
        self.assertEqual(rc.read_text(), edited)
        self.assertEqual(os.readlink(self.launcher), "user-link")

    def test_bash_symlink_conflict_leaves_both_files_alone(self):
        self.release("1.0.0")
        rc = self.home / ".bashrc"
        target = self.home / "dotfiles"
        target.write_text("# mine\n")
        rc.symlink_to(target)
        self.interactive("y\nn\n", status=1)
        self.assertTrue(rc.is_symlink())
        self.assertEqual(target.read_text(), "# mine\n")
        self.assertFalse((self.home / ".profile").exists())
        self.assertFalse(self.launcher.is_symlink())
        self.assertEqual(list(self.native.glob("path.*")), [])

    def test_bash_read_only_second_file_does_not_change_login_profile(self):
        self.release("1.0.0")
        login = self.home / ".bash_login"
        login.write_text("# login\n")
        rc = self.home / ".bashrc"
        rc.write_text("# locked\n")
        rc.chmod(0o444)
        self.interactive("y\nn\n", status=1)
        self.assertEqual(login.read_text(), "# login\n")
        self.assertEqual(rc.read_text(), "# locked\n")
        self.assertFalse(self.launcher.is_symlink())
        self.assertEqual(list(self.native.glob("path.*")), [])
        rc.chmod(0o644)
        self.interactive("y\nn\n")
        self.invoke(self.launcher, "uninstall")
        self.assertEqual(login.read_text(), "# login\n")

    def test_failed_profile_write_can_retry(self):
        self.release("1.0.0")
        rc = self.home / ".zshrc"
        rc.write_text("# keep me\n")
        self.mock_command("mv")
        self.env["FAIL_PROFILE"] = "1"
        self.interactive("y\nn\n", "/bin/zsh", status=74)
        self.assertEqual(rc.read_text(), "# keep me\n")
        self.assertEqual(list(self.native.glob("path.*")), [])
        self.assertFalse(self.launcher.is_symlink())
        del self.env["FAIL_PROFILE"]
        self.interactive("y\nn\n", "/bin/zsh")
        self.invoke(self.launcher, "uninstall")
        self.assertEqual(rc.read_text(), "# keep me\n")

    def test_running_client_blocks_uninstall(self):
        self.release("1.0.0")
        self.interactive("y\nn\n", "/bin/zsh")
        rc = self.home / ".zshrc"
        original = rc.read_bytes()
        with (self.native / "update.lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            self.invoke(self.launcher, "uninstall", success=False)
        self.assertTrue(self.launcher.is_symlink())
        self.assertEqual(rc.read_bytes(), original)
        self.invoke(self.launcher, "uninstall")
        self.assertFalse(rc.exists())

    def test_preview_requires_opt_in_and_manual_return_to_stable(self):
        self.release("1.0.0")
        installer = self.release("1.0.1-rc.1").with_name("install.sh")
        self.install()
        self.invoke("sh", str(installer))
        self.expire()
        self.requests.write_text("")
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.1-rc.1")
        self.assertEqual(self.requests.read_text(), "")
        self.invoke(self.launcher, "update")
        self.assertEqual(self.invoke(self.launcher, "--version"), "nyx-llm 1.0.0")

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
        self.mock_command("mv")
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
        if os.environ.get("FAIL_PROFILE") and dest.name == ".zshrc":
            sys.exit(74)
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
