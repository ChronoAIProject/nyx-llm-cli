"""Terminal and script entry points for managing the three local coding tools."""

import argparse
import fcntl
import getpass
import json
import os
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path

from . import config, discovery, install

TOOLS = config.TOOLS
NAMES = {"codex": "Codex", "claude": "Claude Code", "agy": "Google Antigravity"}
ERRORS = (RuntimeError, ValueError, OSError, subprocess.CalledProcessError)


def state_dir():
    return Path(os.environ.get("NYX_LLM_STATE_DIR", Path.home() / ".config/nyx-llm-cli"))


@contextmanager
def locked():
    directory = state_dir()
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (directory / "operations.lock").open("a") as stream:
        fcntl.flock(stream, fcntl.LOCK_EX)
        yield


def policy(tool):
    path = state_dir() / f"{tool}-updates.json"
    if path.exists():
        return json.loads(path.read_text())
    return {"enabled": False, "last_success": 0}


def save_policy(tool, value):
    config._write_json_atomic(state_dir() / f"{tool}-updates.json", value)


def update_locked(tool, value):
    config.snapshot_existing(tool)
    install.update(tool)
    value["last_success"] = time.time()
    save_policy(tool, value)


def update_if_due(tool):
    with locked():
        value = policy(tool)
        if value["enabled"] and time.time() - value["last_success"] >= 86400:
            update_locked(tool, value)


def pick(title, values, label=str):
    if not values:
        raise ValueError(f"{title}：没有可选项")
    print(f"\n{title}")
    for number, item in enumerate(values, 1):
        print(f"  {number:>2}  {label(item)}")
    while True:
        answer = input("输入编号，或 q 返回 › ").strip()
        if answer.lower() == "q":
            raise Cancelled
        if answer.isascii() and answer.isdecimal() and 1 <= int(answer) <= len(values):
            return values[int(answer) - 1]
        print("请输入列表中的编号。")


class Cancelled(Exception):
    pass


def token_prompt():
    if not os.environ.get("NYXID_TOKEN") and sys.stdin.isatty():
        token = getpass.getpass("NyxID Agent Key（仅本次进程使用）› ").strip()
        if token:
            os.environ["NYXID_TOKEN"] = token


def configure(tool, service_id=None, model=None):
    token_prompt()
    client = discovery.NyxID()
    choices = client.services(tool)
    if service_id:
        selected = next((s for s in choices if s.id == service_id), None)
        if not selected:
            raise ValueError(f"{tool} 无可用连接 {service_id}。运行 services {tool} 查看连接 ID。")
    else:
        selected = pick("选择 NyxID 连接", choices, lambda s: f"{s.name}  {s.id}")
    if not model:
        choices = client.models(selected)
        model = pick("选择模型", choices) if choices else input("输入服务提供的模型 ID › ").strip()
    if not model or not model.strip() or any(ord(c) < 32 for c in model):
        raise ValueError("请输入有效的模型 ID")
    with locked():
        result = config.apply(tool, selected.base_url, model)
    action = "已保存" if result["changed"] else "已选用相同配置"
    print(f'{action} {selected.name} / {model}  {result["last_updated"]}')


def snapshots(tool):
    for entry in config.history(tool):
        print(entry["snapshot_id"], entry["created_at"], entry.get("model") or "", sep="  ")


def status():
    for tool in TOOLS:
        current = config.summary(tool)
        installed = "已安装" if install.installed(tool) else "未安装"
        updates = "开启" if policy(tool)["enabled"] else "关闭"
        print(f'{NAMES[tool]}  {installed}  自动更新{updates}  '
              f'{current.get("model") or "原配置"}  {current.get("base_url") or ""}  '
              f'{current.get("last_updated") or ""}')


def perform(command, tool, args):
    if command == "install":
        with locked():
            config.snapshot_existing(tool)
            changed = install.install(tool)
        print(f'{NAMES[tool]} {"安装完成" if changed else "已安装"}')
    elif command == "update":
        with locked():
            update_locked(tool, policy(tool))
        print(f"{NAMES[tool]} 已完成更新检查")
    elif command == "auto-update":
        with locked():
            value = policy(tool)
            value["enabled"] = args.setting == "on"
            save_policy(tool, value)
        print(f"{tool} auto-update {args.setting}")
    elif command == "services":
        token_prompt()
        for s in discovery.NyxID().services(tool):
            print(s.id, s.name, s.base_url, sep="  ")
    elif command == "configure":
        configure(tool, args.service, args.model)
    elif command == "history":
        if args.json:
            print(json.dumps(config.history(tool), ensure_ascii=False))
        else:
            snapshots(tool)
    elif command == "restore":
        with locked():
            config.restore(tool, args.snapshot)
        print(f"已恢复 {args.snapshot}")
    elif command == "run":
        update_if_due(tool)
        if config.summary(tool).get("last_updated"):
            token_prompt()
        return config.launch(tool, args.arguments)
    return 0


def menu():
    actions = {"选择后端和模型": "configure", "启动": "run", "恢复已保存的配置": "restore",
               "安装": "install", "立即更新": "update", "自动更新设置": "auto-update"}
    while True:
        status()
        try:
            tool = pick("选择工具", TOOLS, NAMES.get)
        except Cancelled:
            return 0
        try:
            action = actions[pick(NAMES[tool], list(actions))]
            args = argparse.Namespace(service=None, model=None, arguments=[])
            if action == "configure" and not install.installed(tool):
                choice = pick("尚未安装", ["安装并配置", "只配置"])
                if choice == "安装并配置":
                    perform("install", tool, args)
            if action == "restore":
                item = pick("选择要恢复的配置", config.history(tool),
                            lambda x: f'{x["created_at"]}  {x.get("model") or ""}  {x["snapshot_id"]}')
                args.snapshot = item["snapshot_id"]
            if action == "auto-update":
                args.setting = pick("通过本工具启动时，每 24 小时更新一次", ["on", "off"])
            perform(action, tool, args)
        except Cancelled:
            continue
        except ERRORS as exc:
            print(exc, file=sys.stderr)


def main(argv=None):
    parser = argparse.ArgumentParser(prog="nyx-llm", description="选择 NyxID 后端并管理本地 AI CLI。无参数进入中文菜单。")
    commands = parser.add_subparsers(dest="command")
    for name, description in [
        ("install", "运行官方安装器"), ("update", "立即更新"), ("auto-update", "按工具设置自动更新"),
        ("services", "列出协议匹配的连接"), ("configure", "选择连接与模型"), ("history", "列出本地备份"),
        ("restore", "恢复配置"), ("run", "使用当前配置启动 CLI"),
    ]:
        cmd = commands.add_parser(name, help=description)
        cmd.add_argument("tool", choices=TOOLS)
        if name == "auto-update":
            cmd.add_argument("setting", choices=("on", "off"))
        if name == "configure":
            cmd.add_argument("--service", metavar="ID")
            cmd.add_argument("--model")
        if name == "history":
            cmd.add_argument("--json", action="store_true")
        if name == "restore":
            cmd.add_argument("snapshot")
        if name == "run":
            cmd.add_argument("arguments", nargs=argparse.REMAINDER)
    commands.add_parser("status", help="显示当前配置与更新时间")
    args = parser.parse_args(argv)
    try:
        if args.command is None:
            return menu()
        if args.command == "status":
            status()
            return 0
        return perform(args.command, args.tool, args)
    except (EOFError, KeyboardInterrupt, Cancelled):
        return 130
    except ERRORS as exc:
        print(f"nyx-llm: {exc}", file=sys.stderr)
        return 1
