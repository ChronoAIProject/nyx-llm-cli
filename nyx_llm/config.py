"""Configuration ownership for nyx-llm-cli.

The module only writes the settings needed to route a local coding CLI to a
NyxID connection. Existing files are copied to a local, mode-0600 snapshot
before a change. Snapshots are content-addressed so repeating an operation
does not create duplicate backups.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import re
import subprocess
import tempfile
import tomllib
from datetime import datetime, timezone
from functools import wraps
from pathlib import Path
from typing import Any, Sequence

from .bridge import local_endpoint
from .install import Installer


TOOLS = ("codex", "claude", "agy")


def _home() -> Path:
    return Path(os.environ.get("HOME", str(Path.home()))).expanduser()


def _state_dir() -> Path:
    configured = os.environ.get("NYX_LLM_STATE_DIR")
    return Path(configured).expanduser() if configured else _home() / ".config" / "nyx-llm-cli"


def config_path(tool: str) -> Path:
    _validate_tool(tool)
    if tool == "codex":
        root = Path(os.environ.get("CODEX_HOME", str(_home() / ".codex"))).expanduser()
    elif tool == "claude":
        root = Path(os.environ.get("CLAUDE_CONFIG_DIR", str(_home() / ".claude"))).expanduser()
    else:
        root = Path(
            os.environ.get("AGY_CONFIG_DIR", str(_home() / ".gemini" / "antigravity-cli"))
        ).expanduser()
    return (root / ("config.toml" if tool == "codex" else "settings.json")).resolve()


def _locked(function):
    @wraps(function)
    def locked(*args, **kwargs):
        root = _state_dir()
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        with (root / ".config.lock").open("a+b") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            return function(*args, **kwargs)
    return locked


def _validate_tool(tool: str) -> None:
    if tool not in TOOLS:
        raise ValueError(f"unsupported tool: {tool}. choose one of {', '.join(TOOLS)}")


def _now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def _manifest_path() -> Path:
    return _state_dir() / "snapshots.json"


def _load_manifest() -> list[dict[str, Any]]:
    path = _manifest_path()
    if not path.is_file():
        return []
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise RuntimeError(f"cannot read snapshot manifest {path}: {exc}") from exc
    if not isinstance(data, list):
        raise RuntimeError(f"snapshot manifest {path} must contain a JSON array")
    return [item for item in data if isinstance(item, dict)]


def _write_json_atomic(path: Path, value: Any) -> None:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    encoded = (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    _write_bytes_atomic(path, encoded, mode=0o600)


def _write_bytes_atomic(path: Path, data: bytes, mode: int = 0o600) -> None:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(temporary, mode)
        os.replace(temporary, path)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def _snapshot(tool: str, path: Path, current: bytes, manifest: list[dict[str, Any]]) -> dict[str, Any]:
    digest = hashlib.sha256(current).hexdigest()
    identity = hashlib.sha256(_semantic_bytes(tool, current)).hexdigest() if _current_timestamp(tool, current) else digest
    for item in manifest:
        if item.get("tool") == tool and item.get("identity", item.get("sha256")) == identity:
            return item

    timestamp = _now()
    snapshot_id = f"{timestamp.replace(':', '').replace('-', '')}-{digest[:12]}"
    directory = _state_dir() / "snapshots" / tool
    destination = directory / f"{snapshot_id}{path.suffix or '.bak'}"
    counter = 2
    while destination.exists():
        snapshot_id = f"{timestamp.replace(':', '').replace('-', '')}-{digest[:12]}-{counter}"
        destination = directory / f"{snapshot_id}{path.suffix or '.bak'}"
        counter += 1
    _write_bytes_atomic(destination, current)
    item = {
        "snapshot_id": snapshot_id,
        "tool": tool,
        "path": str(destination),
        "original_path": str(path),
        "sha256": digest,
        "identity": identity,
        "created_at": timestamp,
    }
    manifest.append(item)
    _write_json_atomic(_manifest_path(), manifest)
    return item


def _json_candidate(tool: str, existing: bytes, base_url: str, model: str | None, timestamp: str) -> bytes:
    try:
        data = json.loads(existing.decode("utf-8")) if existing.strip() else {}
    except (UnicodeDecodeError, ValueError) as exc:
        raise ValueError(f"{tool} settings file is not valid JSON: {exc}") from exc
    if not isinstance(data, dict):
        raise ValueError(f"{tool} settings file must contain a JSON object")

    managed = data.get("nyx_llm_cli")
    if not isinstance(managed, dict):
        managed = {}
    managed.update({"tool": tool, "base_url": base_url, "last_updated": timestamp})
    if model:
        managed["model"] = model
    else:
        managed.pop("model", None)
    data["nyx_llm_cli"] = managed

    if tool == "claude":
        environment = data.get("env")
        if not isinstance(environment, dict):
            environment = {}
        environment["ANTHROPIC_BASE_URL"] = base_url
        if model:
            environment["ANTHROPIC_MODEL"] = model
        data["model"] = model if model else data.get("model")
        # Existing provider secrets stay in the original snapshot; managed launches
        # receive only the ephemeral local credential.
        for name in ("ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"):
            environment.pop(name, None)
        data["env"] = environment
    else:
        # Antigravity reads custom models when modelProvider is gemini. The
        # token is deliberately injected at launch and never written here.
        data["modelProvider"] = "gemini"
        if model:
            model_name = f"gemini-api://{base_url.rstrip('/')}/models/{model}"
            custom_config = data.get("customModelsConfig")
            custom_config = custom_config if isinstance(custom_config, dict) else {}
            custom = custom_config.get("customModels")
            custom = custom if isinstance(custom, dict) else {}
            custom = {
                key: entry for key, entry in custom.items()
                if not (isinstance(entry, dict) and entry.get("modelName", "").startswith("gemini-api://") and entry.get("label", "").startswith("NyxID · "))
            }
            custom[model] = {"modelName": model_name, "label": f"NyxID · {model}"}
            data["model"] = f"NyxID · {model}"
            custom_config["customModels"] = custom
            data["customModelsConfig"] = custom_config
    return (json.dumps(data, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


_ROOT_SECTION = re.compile(r"(?m)^[ \t]*\[[^\n]+\][ \t]*(?:#.*)?$")


def _toml_string(value: str) -> str:
    return json.dumps(value, ensure_ascii=False)


def _replace_root_key(text: str, key: str, value: str) -> str:
    section_start = _ROOT_SECTION.search(text)
    end = section_start.start() if section_start else len(text)
    root = text[:end]
    rest = text[end:]
    line = f"{key} = {_toml_string(value)}"
    pattern = re.compile(rf'(?m)^[ \t]*(?:{key}|"{key}"|\'{key}\')[ \t]*=[ \t]*.*$')
    if pattern.search(root):
        root = pattern.sub(lambda _: line, root, count=1)
    else:
        root = root.rstrip("\n") + "\n" + line + "\n"
    return root + rest


def _replace_section_key(section: str, key: str, value: str) -> str:
    line = f"{key} = {_toml_string(value)}"
    pattern = re.compile(rf'(?m)^[ \t]*(?:{key}|"{key}"|\'{key}\')[ \t]*=[ \t]*.*$')
    if pattern.search(section):
        return pattern.sub(lambda _: line, section, count=1)
    return section.rstrip("\n") + "\n" + line + "\n"


def _codex_candidate(existing: bytes, base_url: str, model: str | None, timestamp: str) -> bytes:
    try:
        text = existing.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"codex config is not UTF-8: {exc}") from exc
    expected = tomllib.loads(text)
    text = text.rstrip("\n")
    text = _replace_root_key(text, "model_provider", "nyxid")
    text = _replace_root_key(text, "openai_base_url", base_url)
    if model:
        text = _replace_root_key(text, "model", model)

    section = re.search(r"(?m)^\[model_providers\.nyxid\]\s*$", text)
    provider_values = {
        "name": "NyxID",
        "base_url": base_url,
        "wire_api": "responses",
        "env_key": "NYXID_TOKEN",
    }
    if section:
        next_section = _ROOT_SECTION.search(text[section.end() :])
        end = section.end() + next_section.start() if next_section else len(text)
        current = text[section.start() : end]
        for key, value in provider_values.items():
            current = _replace_section_key(current, key, value)
        text = text[: section.start()] + current.rstrip("\n") + "\n" + text[end:]
    else:
        text += "\n\n[model_providers.nyxid]\n"
        for key, value in provider_values.items():
            text += f"{key} = {_toml_string(value)}\n"

    text = re.sub(r"(?m)^# nyx-llm-cli: last_updated = .*\n?", "", text).rstrip("\n")
    text += f'\n# nyx-llm-cli: last_updated = {_toml_string(timestamp)}\n'
    candidate = text.encode("utf-8")
    try:
        parsed = tomllib.loads(candidate.decode("utf-8"))
        expected["model_provider"] = "nyxid"
        expected["openai_base_url"] = base_url
        if model:
            expected["model"] = model
        expected.setdefault("model_providers", {}).setdefault("nyxid", {}).update(provider_values)
        if expected != parsed:
            raise ValueError("cannot update this TOML layout without changing unrelated settings")

    except (tomllib.TOMLDecodeError, UnicodeDecodeError) as exc:
        raise ValueError(f"generated codex config is invalid TOML: {exc}") from exc
    return candidate


def _semantic_bytes(tool: str, value: bytes) -> bytes:
    """Compare configuration while ignoring our own timestamp marker."""
    if tool == "codex":
        text = value.decode("utf-8")
        return re.sub(r"(?m)^# nyx-llm-cli: last_updated = .*\n?", "", text).rstrip().encode()
    try:
        data = json.loads(value.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return value
    if isinstance(data, dict) and isinstance(data.get("nyx_llm_cli"), dict):
        data["nyx_llm_cli"] = dict(data["nyx_llm_cli"])
        data["nyx_llm_cli"].pop("last_updated", None)
    return (json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(",", ":"))).encode()


def _candidate(tool: str, existing: bytes, base_url: str, model: str | None, timestamp: str) -> bytes:
    if not base_url.strip():
        raise ValueError("base_url must not be empty")
    if tool == "codex":
        return _codex_candidate(existing, base_url.strip(), model, timestamp)
    return _json_candidate(tool, existing, base_url.strip(), model, timestamp)


@_locked
def apply(tool: str, base_url: str, model: str | None = None) -> dict[str, Any]:
    """Apply a NyxID endpoint without persisting a new credential."""
    _validate_tool(tool)
    path = config_path(tool)
    current = path.read_bytes() if path.exists() else b"{}\n" if tool != "codex" else b""
    timestamp = _now()
    desired = _candidate(tool, current, base_url, model, timestamp)
    if _current_timestamp(tool, current) and _semantic_bytes(tool, desired) == _semantic_bytes(tool, current):
        return {
            "tool": tool,
            "config_path": str(path),
            "changed": False,
            "backup": None,
            "last_updated": _current_timestamp(tool, current),
        }

    manifest = _load_manifest()
    backup = _snapshot(tool, path, current, manifest) if path.exists() else None
    _write_bytes_atomic(path, desired)
    return {
        "tool": tool,
        "config_path": str(path),
        "changed": True,
        "backup": backup,
        "last_updated": timestamp,
    }


def _current_timestamp(tool: str, value: bytes) -> str | None:
    if tool == "codex":
        match = re.search(rb"^# nyx-llm-cli: last_updated = \"?([^\"\n]+)\"?\s*$", value, re.MULTILINE)
        return match.group(1).decode("utf-8") if match else None
    try:
        data = json.loads(value.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    managed = data.get("nyx_llm_cli") if isinstance(data, dict) else None
    return managed.get("last_updated") if isinstance(managed, dict) else None


def history(tool: str | None = None) -> list[dict[str, Any]]:
    """Return snapshots, newest first, optionally limited to one tool."""
    if tool is not None:
        _validate_tool(tool)
    items = _load_manifest()
    if tool:
        items = [item for item in items if item.get("tool") == tool]
    return list(reversed(items))


@_locked
def restore(tool: str, snapshot_id: str) -> dict[str, Any]:
    """Restore one snapshot, preserving the current file as another snapshot."""
    _validate_tool(tool)
    item = next((entry for entry in _load_manifest() if entry.get("tool") == tool and entry.get("snapshot_id") == snapshot_id), None)
    if item is None:
        raise FileNotFoundError(f"snapshot not found: {tool}/{snapshot_id}")
    source = Path(str(item.get("path", "")))
    if not source.is_file():
        raise FileNotFoundError(f"snapshot data is missing: {source}")
    target = config_path(tool)
    current = target.read_bytes() if target.exists() else b""
    manifest = _load_manifest()
    backup = _snapshot(tool, target, current, manifest) if target.exists() else None
    saved = source.read_bytes()
    if hashlib.sha256(saved).hexdigest() != item["sha256"]:
        raise RuntimeError("snapshot content has changed")
    if not target.exists() or saved != current:
        _write_bytes_atomic(target, saved)
    return {"tool": tool, "config_path": str(target), "restored": snapshot_id, "backup": backup}


def launch(tool: str, args: Sequence[str] = ()) -> int:
    """Launch a configured CLI with the NyxID token supplied only by env."""
    _validate_tool(tool)
    executable = Installer().executable(tool)
    if executable is None:
        raise RuntimeError(f"{tool} is not installed")
    environment = os.environ.copy()
    token = environment.pop("NYXID_TOKEN", "")
    selected = summary(tool)
    if not selected:
        return subprocess.call([executable, *args], env=environment)
    if not token:
        raise RuntimeError("NYXID_TOKEN is required to launch a NyxID-backed CLI")
    if tool == "codex":
        environment["NYXID_TOKEN"] = token
        return subprocess.call([executable, *args], env=environment)
    with local_endpoint(selected["base_url"], token, tool) as (endpoint, key):
        if tool == "claude":
            env = {"ANTHROPIC_BASE_URL": endpoint, "ANTHROPIC_AUTH_TOKEN": key}
            environment.update(env)
            # Command settings override any saved env values for this process.
            options = ["--settings", json.dumps({"env": env})]
        else:
            environment.update(GOOGLE_GEMINI_BASE_URL=endpoint, GEMINI_API_KEY=key)
            model = selected.get("model")
            options = ["--model", f"gemini-api://{endpoint}/models/{model}"] if model else []
        return subprocess.call([executable, *options, *args], env=environment)


@_locked
def snapshot_existing(tool: str) -> dict[str, Any] | None:
    """Create the content-addressed pre-change snapshot for an existing file."""
    _validate_tool(tool)
    path = config_path(tool)
    if not path.is_file():
        return None
    current = path.read_bytes()
    manifest = _load_manifest()
    return _snapshot(tool, path, current, manifest)


def summary(tool: str) -> dict[str, Any]:
    """Read the current NyxID-managed values without exposing credentials."""
    _validate_tool(tool)
    path = config_path(tool)
    if not path.is_file():
        return {}
    value = path.read_bytes()
    if tool == "codex":
        try:
            parsed = tomllib.loads(value.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            return {}
        if parsed.get("model_provider") != "nyxid" or not _current_timestamp(tool, value):
            return {}
        provider = parsed.get("model_providers", {}).get("nyxid", {})
        return {
            "base_url": provider.get("base_url") or parsed.get("openai_base_url"),
            "model": parsed.get("model"),
            "last_updated": _current_timestamp(tool, value),
        }
    try:
        parsed = json.loads(value.decode("utf-8"))
    except (ValueError, UnicodeDecodeError):
        return {}
    managed = parsed.get("nyx_llm_cli") if isinstance(parsed, dict) else {}
    if not isinstance(managed, dict) or managed.get("tool") != tool or not managed.get("base_url"):
        return {}
    return {
        "base_url": managed["base_url"],
        "model": managed.get("model") if isinstance(managed, dict) else None,
        "last_updated": _current_timestamp(tool, value),
    }
