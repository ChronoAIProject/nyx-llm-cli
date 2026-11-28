# nyx-llm-cli

在一个中文终端菜单里安装 Codex、Claude Code 或 Google Antigravity CLI（agy），选择自己的 NyxID 连接和模型，随时恢复原配置。

## 开始使用

需要 Linux、macOS 或 WSL，Python 3.11+、Bash 和 curl。先在 NyxID 连接至少一个模型服务，并创建可访问该连接且具有 `proxy` 权限的 Agent Key。

```sh
git clone https://github.com/chrono-harness/nyx-llm-cli.git ~/nyx-llm-cli
cd ~/nyx-llm-cli
./nyx-llm
```

输入工具编号，选「选择后端和模型」。尚未安装时可直接运行官方安装器。菜单会提示隐藏输入 Agent Key。自托管用户先设置 `NYXID_BASE_URL` 为部署地址，例如 `https://nyxid.example.org`。脚本调用通过环境变量 `NYXID_TOKEN` 提供密钥。

从可用连接中选定后端，再选择模型。服务未公布模型列表时，可以输入服务支持的模型 ID。返回菜单选「启动」，或使用 `./nyx-llm run claude`。输入 `q` 返回上一层或退出菜单。

| 工具 | 可选连接 | 本地配置 |
| --- | --- | --- |
| Codex | OpenAI Responses | `~/.codex/config.toml` |
| Claude Code | Anthropic Messages | `~/.claude/settings.json` |
| agy | Google AI 的 Gemini 原生接口 | `~/.gemini/antigravity-cli/settings.json` |

程序从 NyxID 的 `GET /api/v1/keys` 枚举连接，使用返回的实例地址访问后端。同一服务的个人和工作连接分别显示。运行 Claude Code 或 agy 时，请用本工具的「启动」入口加载对应的连接与鉴权。

## 切换、备份与更新

```sh
./nyx-llm services codex
./nyx-llm configure codex --service <连接ID> --model <模型ID>
./nyx-llm status
./nyx-llm history codex
./nyx-llm restore codex <快照ID>
./nyx-llm run codex
```

安装、更新和改写设置之前，现有的 CLI 设置文件会备份到 `~/.config/nyx-llm-cli/`。备份可能包含原文件中已有的凭据，文件权限为 0600。恢复按原始字节写回，同时保留切换前的配置。重复选择相同的连接和模型会保留原更新时间，内容相同的备份只存一次。`NYX_LLM_STATE_DIR` 可指定其他私有状态目录。

```sh
./nyx-llm install agy
./nyx-llm update agy
./nyx-llm auto-update agy on
./nyx-llm auto-update agy off
```

自动更新按工具开启。在菜单或 `run` 启动该工具时检查上次成功更新时间，超过 24 小时会先执行官方更新。关闭电脑或直接启动厂商命令时，这个调度器不会运行。官方安装脚本和更新命令需要联网。

## Docker 验收

```sh
sh scripts/docker-test.sh
sh scripts/docker-live-test.sh
```

第一条命令在禁网容器里，以模拟安装器和本地 NyxID 服务验证选择、备份、切换和恢复。第二条命令在联网容器中运行真实官方安装器及更新器，打印工具版本。两者都使用容器自己的用户目录。

[交付路线图](docs/roadmap.md) · [GitHub 里程碑](https://github.com/chrono-harness/nyx-llm-cli/milestone/1) · [Chrono Harness 开发环境](.chrono-harness/USAGE.md)
