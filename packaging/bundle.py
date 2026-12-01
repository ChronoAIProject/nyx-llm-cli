"""Package the arm64 binary and Finder launcher with their executable modes."""
from pathlib import Path
import stat
import sys
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

files = {
    "nyx-llm": Path("dist/nyx-llm-macos-arm64"),
    "Nyx LLM.command": Path("packaging/Nyx LLM.command"),
}
with ZipFile(sys.argv[1], "w") as bundle:
    for name, path in files.items():
        entry = ZipInfo(name)
        entry.create_system = 3  # POSIX file permissions
        mode = path.stat().st_mode
        if not stat.S_ISREG(mode) or not mode & stat.S_IXUSR:
            raise ValueError(f"{path} is not executable")
        entry.external_attr = (stat.S_IFREG | 0o755) << 16
        bundle.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)
with ZipFile(sys.argv[1]) as bundle:
    if bundle.testzip() is not None or bundle.namelist() != list(files):
        raise ValueError("macOS ZIP verification failed")
    for entry in bundle.infolist():
        if stat.S_IMODE(entry.external_attr >> 16) != 0o755:
            raise ValueError(f"missing executable mode for {entry.filename}")
