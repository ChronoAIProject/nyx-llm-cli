"""Install and update the supported coding CLIs.

The adapters intentionally invoke the vendors' own installers.  They do not
download or interpret a release manifest themselves, which keeps release
selection and checksum verification in the upstream installer.  A downloaded
script is saved first, then executed from a temporary file so a shell pipeline
cannot accidentally combine a partial response with an interpreter.

Installer references:

* Codex: https://github.com/openai/codex#quickstart
* Claude Code: https://code.claude.com/docs/en/setup
* Antigravity (``agy``): https://antigravity.google/docs/getting-started?tab=cli
"""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Mapping, Sequence


class InstallError(RuntimeError):
    """Raised when a supported CLI cannot be installed or updated."""


@dataclass(frozen=True)
class ToolSpec:
    command: str
    installer_url: str
    shell: str
    installer_env: tuple[tuple[str, str], ...] = ()


TOOL_SPECS: dict[str, ToolSpec] = {
    "codex": ToolSpec(
        command="codex",
        installer_url="https://chatgpt.com/codex/install.sh",
        shell="sh",
        installer_env=(("CODEX_NON_INTERACTIVE", "1"),),
    ),
    "claude": ToolSpec(
        command="claude",
        installer_url="https://claude.ai/install.sh",
        shell="bash",
    ),
    "agy": ToolSpec(
        command="agy",
        installer_url="https://antigravity.google/cli/install.sh",
        shell="bash",
    ),
}


CommandRunner = Callable[..., subprocess.CompletedProcess[str]]
Which = Callable[[str], str | None]


class Installer:
    """Small, mockable boundary around vendor install and update commands."""

    def __init__(
        self,
        *,
        runner: CommandRunner = subprocess.run,
        which: Which = shutil.which,
        environ: Mapping[str, str] | None = None,
        home: Path | None = None,
    ) -> None:
        self.runner = runner
        self.which = which
        self.environ = dict(os.environ if environ is None else environ)
        self.home = Path.home() if home is None else Path(home)

    @staticmethod
    def _spec(tool: str) -> ToolSpec:
        try:
            return TOOL_SPECS[tool]
        except KeyError as exc:
            choices = ", ".join(sorted(TOOL_SPECS))
            raise InstallError(f"unsupported tool {tool!r}; choose {choices}") from exc

    def executable(self, tool: str) -> str | None:
        """Return the current executable path, including standard user bins."""

        spec = self._spec(tool)
        found = self.which(spec.command)
        if found:
            return found
        for directory in (self.home / ".local" / "bin", self.home / "bin"):
            candidate = directory / spec.command
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return str(candidate)
        return None

    def installed(self, tool: str) -> bool:
        return self.executable(tool) is not None

    def _downloader(self) -> str:
        for name in ("curl", "wget"):
            path = self.which(name)
            if path:
                return path
        raise InstallError("curl or wget is required to download a vendor installer")

    def _download(self, spec: ToolSpec, destination: Path) -> None:
        downloader = self._downloader()
        if Path(downloader).name == "curl":
            command: Sequence[str] = [
                downloader,
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--output",
                str(destination),
                spec.installer_url,
            ]
        else:
            command = [downloader, "--quiet", "--output-document", str(destination), spec.installer_url]
        self.runner(command, check=True, text=True, capture_output=True, cwd="/")

    def install(self, tool: str) -> bool:
        """Install a tool and return whether this invocation changed anything.

        Existing installations are left alone.  This is important for the
        user's existing auth and package-manager ownership.  The explicit
        ``update`` operation is available when a refresh is requested.
        """

        spec = self._spec(tool)
        if self.installed(tool):
            return False
        with tempfile.TemporaryDirectory(prefix="nyx-llm-installer-") as directory:
            script = Path(directory) / f"{spec.command}-install.sh"
            self._download(spec, script)
            environment = dict(self.environ)
            environment.update(dict(spec.installer_env))
            self.runner(
                [spec.shell, str(script)],
                check=True,
                text=True,
                cwd="/",
                env=environment,
            )
        if not self.installed(tool):
            raise InstallError(f"{tool} installer completed but {spec.command!r} was not found")
        return True

    def update(self, tool: str) -> None:
        """Ask the vendor CLI to update itself without an interactive TTY.

        Codex's standalone ``codex update`` delegates to its official
        installer with ``CODEX_NON_INTERACTIVE=1``. Claude Code documents
        ``claude update`` and Antigravity documents ``agy update``. All three
        are therefore invoked through the installed executable with stdin
        detached. Package-manager ownership is left intact.
        """

        executable = self.executable(tool)
        if executable is None:
            raise InstallError(f"{tool} is not installed; run install first")
        environment = dict(self.environ)
        if tool == "codex":
            environment["CODEX_NON_INTERACTIVE"] = "1"
        self.runner(
            [executable, "update"],
            check=True,
            text=True,
            cwd="/",
            env=environment,
            stdin=subprocess.DEVNULL,
        )


def installed(tool: str) -> bool:
    return Installer().installed(tool)


def install(tool: str) -> bool:
    return Installer().install(tool)


def update(tool: str) -> None:
    Installer().update(tool)
