# Nyx LLM

在中文全屏终端里管理 NyxID、Codex、Claude Code 和 Google Antigravity。用方向键和回车安装工具、登录、连接模型服务、选择模型和启动客户端。CLI 用户和 TUI 用户运行同一份 Rust 程序。

## 打开界面

**Apple Silicon Mac** 可以下载构建工件 **Nyx-LLM-macOS-arm64.zip**，解压后双击 **Nyx LLM.command**。这个包只需系统终端。二进制在 Linux Docker 中构建并静态校验，使用 ad hoc 签名，尚未经过 Apple 公证或 macOS 实机交互验收。[GitHub 构建与下载](https://github.com/ChronoAIProject/nyx-llm-cli/actions/workflows/nyx-llm-cli.yml?query=branch%3Adev)

**Docker 用户**可以解压本仓源码。在 Mac 上双击源码目录中的 **Nyx LLM.command**，Linux 或 WSL 用户从本目录打开 `./nyx-llm`。第一次打开会构建应用。使用 Colima 的机器可以由启动器启动专用虚拟机。

1. 选择 **NyxID → 设备登录**。程序自动安装私有 NyxID CLI。打开授权页面，核对设备码并批准。可以在另一台设备上完成。返回界面选「继续登录」。
2. 在同一首页选择 **Codex**、**Claude Code** 或 **Google Antigravity**。选择安装，再选择「配置连接和模型」。
3. 已有兼容连接时，按名称和实例 ID 选择连接，再选择模型。若多协议网关已保存密钥但未出现在推荐列表里，选「按当前客户端协议使用其他连接」。上游需要支持该客户端的协议。选择「添加供应商连接 → llm.aelf.dev」后，默认浏览器会打开 NyxID 填写页，上游地址已按客户端预填。在网页保存对应分组的 key，回到界面按「已填写，读取连接」。也可以选择供应商官方端点。没有桌面浏览器时可在手机扫码填写。授权范围须允许所选服务。服务没有模型列表时，可以在界面填写模型 ID。
4. 从工具页选择「启动」。客户端退出后回到工具页。之后可在这里切换模型、查看历史、恢复选择或开启每 24 小时的启动时更新。

自托管用户可以在 NyxID 工具页修改部署地址。Docker 内的回环地址指向容器本身。浏览器授权所用的页面地址须能从执行批准的设备访问。

## 数据与工作目录

启动器使用两个 Docker 卷。**nyx-llm-home** 保存应用管理的四款工具、登录状态和模型选择，**nyx-llm-work** 提供客户端的持久工作目录。可在这个工作目录克隆项目。启动器不挂载宿主 HOME、Docker socket 或现役 CLI 目录。

直接运行原生 Rust 二进制时，客户端使用调用者的当前工作目录。应用将管理数据写入 `~/.config/nyx-llm-cli/rust-v1/`。设置 `NYX_LLM_STATE_DIR` 可更换父目录。工具安装在各自的私有版本目录，验证可运行后切换。应用调用的厂商客户端使用私有 HOME。

旧版 Python 曾经写入厂商配置并在状态目录保存原件。新版本从独立目录开始，模型选择历史从第一次设置起记录。旧版原件和清单仍在原位置。如需恢复旧版曾经改写的文件，使用原安装版本的恢复入口。[旧版说明与快照命令](https://github.com/ChronoAIProject/nyx-llm-cli/tree/81d04aa16f43443b84caf093126f6d1f6e69145f)

## 脚本入口

```sh
./nyx-llm status
./nyx-llm login --no-wait
./nyx-llm resume
./nyx-llm connect agy --upstream aelf
./nyx-llm services codex
./nyx-llm services claude --all
./nyx-llm models codex --service CONNECTION_ID
./nyx-llm configure codex --service CONNECTION_ID --model MODEL_ID
./nyx-llm run codex exec --help
./nyx-llm history codex --json
./nyx-llm restore codex SNAPSHOT_ID
```

脚本可以通过 `NYXID_TOKEN` 注入已有的 Agent Key，自托管部署同时设置 `NYXID_BASE_URL`。设备登录用户直接使用应用内的登录状态。成功时返回 0，参数错误返回 2，操作失败返回 1，运行客户端时传回客户端退出状态。非交互环境省略参数会输出帮助。

## Docker 开发与验收

```sh
docker run --rm -it --mount "type=bind,src=$PWD,dst=/work" -w /work -e CARGO_TARGET_DIR=/tmp/nyx-target rust:1.94-bookworm bash
sh scripts/docker-test.sh
sh scripts/docker-live-test.sh
```

第一行用于打开只有项目挂载的开发环境。后两行从 Docker 宿主分别启动普通用户的禁网验收与联网验收。离线场景覆盖真实伪终端选模、CLI 状态、失败恢复、回环适配和生产目录哨兵。联网场景下载安装真实厂商程序，测试端点核对客户端发送的模型、路径和认证信息。

[详细设计与交付顺序](docs/roadmap.md) · [GitHub 里程碑](https://github.com/ChronoAIProject/nyx-llm-cli/milestone/2)
