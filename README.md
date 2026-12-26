# Nyx LLM

Nyx LLM 会登录 NyxID、查找可用连接和模型，并在工作目录启动 Codex、Claude Code 或 Google Antigravity。终端界面为英文。

| 用途 | 启动方式 | 默认工作目录 | 查看状态 |
| --- | --- | --- | --- |
| 正式安装 | 安装后运行 `nyx-llm` | 本机当前项目目录 | `nyx-llm status` |
| 本机原生开发 | 在源码根目录运行 `cargo run --locked` | 本机源码根目录 | `cargo run --locked -- status` |
| Docker 隔离开发 | 在源码根目录运行 `./dev-docker` | 容器内的 `/workspace` | `./dev-docker status` |
| macOS 双击 Docker | 双击源码根目录的 `Dev Docker.command` | 容器内的 `/workspace` | 在源码根目录运行 `./dev-docker status` |

正式安装和本机原生开发默认共用当前用户的工具、登录状态和模型选择。两个 Docker 入口在同一 Docker 引擎上共用容器卷，与本机分开保存。

## 本机安装

请在信任的项目目录安装和启动。运行 `nyx-llm tui` 可手动管理工具、模型、账户和档案。

在 Ubuntu（x86_64、arm64）或 Apple Silicon Mac 的终端运行这一行。Linux 程序在 Debian 12 构建，建议使用 Ubuntu 24.04 或更新版本。

```sh
curl -fsSL https://github.com/ChronoAIProject/nyx-llm-cli/releases/latest/download/install.sh | sh
```

交互安装会创建当前用户的命令，必要时为 Bash 或 Zsh 添加可撤销的 PATH 设置，并立即在当前目录启动。遇到其他程序占用同名文件时保留它，使用 `~/.local/share/nyx-llm-cli/native/launcher`。无需 sudo。

1. 首次使用时，程序会按需安装 NyxID 并打开浏览器。请在网页核对并批准本人的登录请求。浏览器未打开时可扫码或按 `o`。批准后终端自动继续，设备码过期会换新。按 Esc 可取消等待。
2. 应用优先使用当前部署已保存的配置。多款客户端已有配置时按 Codex、Claude Code、Antigravity 顺序取首个。首次使用优先考虑已安装的客户端和有兼容连接的服务，缺少客户端时自动安装。连接和模型按 ID 排序，跳过不可用项。不会自动切换到单独计费的 NyxID Platform。
3. 没有兼容连接时，应用打开对应官方供应商的 NyxID 表单。若账号没有凭据，需要本人在网页提供。保存后终端自动刷新。连接缺少可用模型列表时，应用会说明原因，保留已有配置。
4. 客户端在当前目录启动，退出码传回终端。要手动选项目或克隆仓库，使用 `nyx-llm tui` 的 **Guided setup**。请勿把令牌或密码写进 Git 地址。

### 日常使用

```sh
nyx-llm start
nyx-llm open codex .
nyx-llm open codex ~/work/my-app -- --version
nyx-llm open codex ./new-project --clone git@github.com:owner/repo.git
```

`open` 使用已选模型，只更改客户端工作目录。克隆目标必须是尚不存在的新目录，父目录须已存在。`nyx-llm` 和 `nyx-llm start` 在终端中使用同一套自动流程。非交互安装沿用 `~/.local/bin/nyx-llm` 入口，跳过 PATH 修改和自动打开。

### 撤销与更新

运行 `~/.local/bin/nyx-llm uninstall` 撤销用户命令和安装器添加的 PATH 配置。重新打开终端即可。用户后来写入的其他内容、项目、登录记录、模型选择、厂商工具和私有启动器都会保留。若手动编辑过受管配置段，请先核对安装器的提示。单独应用的厂商配置可通过下文的备份功能恢复。

安装版启动时每天检查一次稳定版更新，可运行 `nyx-llm update` 立即升级，或设置 `NYX_LLM_NO_UPDATE=1` 关闭自动检查。直接下载的独立二进制可加执行权限后运行。macOS 程序使用 ad hoc 签名，构建时在 Linux Docker 中检查 Mach-O 架构、最低系统版本和签名。[版本和校验文件](https://github.com/ChronoAIProject/nyx-llm-cli/releases/latest)

Apple Silicon 用户也可从 [Actions 构建工件](https://github.com/ChronoAIProject/nyx-llm-cli/actions/workflows/nyx-llm-cli.yml?query=branch%3Adev) 下载原生包 `Nyx-LLM-macOS-arm64.zip`。解压后双击包内的 `Nyx LLM.command`，即可在本机运行同包的程序，默认工作目录为 `~/.config/nyx-llm-cli/rust-v1/workspace`，无需 Docker。

## Docker 与首次登录

在源码根目录运行 `./dev-docker`，或在 Mac 上双击 `Dev Docker.command` 调用同一个启动器。首次启动会构建应用。使用 Colima 的机器可以由启动器启动专用虚拟机。要按下面的步骤手动登录和选模型，请运行 `./dev-docker tui`。

1. 选择 **NyxID → Sign in**。程序复用容器中的 NyxID CLI，缺少时为容器用户安装。程序会尝试打开本机浏览器。在网页批准登录，若网页提示输入代码，使用终端显示的代码。如果预填页打不开，可选 **Open manual sign-in page** 并输入界面上的代码。也可以在另一台设备上完成，再回到终端继续登录。
2. 在同一首页选择 **Codex**、**Claude Code** 或 **Google Antigravity**。首次使用时可以安装缺少的工具，已有的工具直接选择 **Set connection and model**。
3. 在连接或模型列表按 `/`，输入名称或 ID 的一部分，用方向键和回车选择。按 Esc 清除筛选。若多协议网关没有出现在推荐列表里，选 **Use other connections with this protocol**。这里也会出现非模型服务，请核对实例 ID 和上游协议。没有模型列表时可用 **Enter model ID** 手动填写。
4. 需要新连接时，选 **Add provider connection → llm.aelf.dev** 或供应商官方端点。在 NyxID 网页保存对应分组的密钥，授权允许访问该服务，列表会自动刷新。没有桌面浏览器时可在手机扫码填写。
5. 从工具页选择对应的 **Launch** 菜单项。客户端退出后回到工具页。之后可在这里切换模型、查看历史、恢复选择或开启每 24 小时的启动时更新。

自托管用户可以在 NyxID 工具页修改部署地址。Docker 内的回环地址指向容器本身。浏览器授权所用的页面地址须能从执行批准的设备访问。

**日常使用**时，工具页的 **Launch** 和对应的启动命令（如 `./dev-docker run codex`）都通过 NyxID 使用当前部署上次选定的连接和模型。若换到新部署，先选一次模型。切回原部署会找回原来的选择和历史。可以在另一个终端切换模型，正在运行的会话继续使用原选择。若菜单上的选择已过时，启动前会刷新工具页，核对后再按回车。

终端每 5 秒检查一次设备授权，NyxID 指定更长等待时间时以它为准。拒绝后会停止。全屏界面最多自动换码 3 次，交互式脚本命令最多 1 次。取消后再次打开可继续待批准的登录。

### Antigravity 使用 NyxID 平台额度

在 **Google Antigravity → Set connection and model** 选择 **NyxID Platform**，再选择账号可用的模型。平台按 NyxID 价格单独计费。已有的个人 Google 连接继续使用它自己的密钥。连接失效时，程序会显示错误，只有你主动切换才会改变计费来源。

```sh
./dev-docker services agy
./dev-docker models agy --service nyxid-platform
./dev-docker configure agy --service nyxid-platform --model MODEL_ID
./dev-docker run agy
```

请将 `MODEL_ID` 换成列表中的完整 `nyxid/...` 名称。可用型号、价格与权限取决于当前账号和部署。在本机运行 `nyxid models list` 查看的是本机 NyxID CLI 当前账号的报价。容器中使用的 Agent Key 还须有相应调用权限。

平台模式通过容器内的中继把 Gemini 文本和函数工具对话转成 NyxID Chat 请求。每轮等平台返回完整结果再交给客户端。暂不支持文件、图片或供应商托管工具。需要原生 Gemini 接口时，选个人 Google 连接。

## 数据与工作目录

本机原生模式使用当前 shell 的 `PATH` 和工作目录，默认将应用状态保存在 `~/.config/nyx-llm-cli/rust-v1/`。已有命令直接用于启动和登录。缺少的命令由上游安装器为当前用户安装。

Docker 启动器使用两个卷。**nyx-llm-home** 保存容器用户的工具、配置、登录状态和模型选择，**nyx-llm-work** 提供持久工作目录 `/workspace`。可在这里用容器用户的 Git 凭据克隆项目。启动器不挂载本机项目目录、HOME、Docker socket 或本机 CLI 目录。

用表中的 `status` 命令核对各自的工具路径、部署、连接和模型。外部安装的工具继续由原包管理器更新。应用安装的工具可在工具页更新，例如更新 Codex 时，本机用 `nyx-llm update codex`，Docker 用 `./dev-docker update codex`。旧版应用内副本保留在原处。

## 备份、切换和临时使用配置

在客户端工具页选择 **Configuration profiles**。打开后，当前设置会自动备份并显示在首项。选择 **Browse for a settings file**，用方向键进入文件夹并选取文件。程序按文件名保存导入的档案，重名时保留两个版本。选中档案后可选择以下操作。

- **Apply to global configuration** 先保存当前设置为可恢复的备份，然后替换该客户端的用户配置。之后直接运行厂商命令也会使用新设置。选中备份再应用即可撤回。
- **Launch once with this profile** 从当前工作目录启动同一个 CLI，为本次运行使用临时 HOME 和所选配置。客户端退出后清理临时目录。该进程可使用从 shell 导出的提供商凭据。

若当前设置文件无法备份，档案菜单和 `profile list` 会提示原因，已保存的档案仍可列出并临时使用。替换全局设置前需要先解决备份错误。

配置档案保存 Codex 的 `config.toml`、Claude Code 或 Antigravity 的 `settings.json`。全局操作遵循 `CODEX_HOME`、`CLAUDE_CONFIG_DIR`、`AGY_CONFIG_DIR`。未设置时使用厂商默认位置。档案位于 `~/.config/nyx-llm-cli/rust-v1/` 下各工具的目录，设置文件中自带的凭据也可能包含在档案内。厂商独立账户文件及操作系统钥匙串由各客户端管理。NyxID 连接、模型选择和应用登录仍可从工具页管理。

以下示例操作本机当前用户的配置。

```sh
nyx-llm profile backup codex personal
nyx-llm profile import codex ./work.toml
nyx-llm profile run codex work --version
nyx-llm profile apply codex work --yes
nyx-llm profile list codex
nyx-llm profile restore codex personal --yes
```

旧版 Python 曾经写入厂商配置并在状态目录保存原件。新版本从独立目录开始，模型选择历史从第一次设置起记录。旧版原件和清单仍在原位置。如需恢复旧版曾经改写的文件，使用原安装版本的恢复入口。[旧版说明与快照命令](https://github.com/ChronoAIProject/nyx-llm-cli/tree/81d04aa16f43443b84caf093126f6d1f6e69145f)

## 脚本入口

以下示例在源码根目录运行，使用 Docker。要操作本机状态，正式安装后将 `./dev-docker` 换成 `nyx-llm`，原生开发时换成 `cargo run --locked --`。首次登录时，在网页批准 `login --no-wait` 显示的请求后再运行 `resume`。已有 Agent Key 的脚本可以直接使用下文的环境变量。

```sh
./dev-docker status
./dev-docker login --no-wait
./dev-docker resume
./dev-docker connect agy --upstream aelf
./dev-docker services codex
./dev-docker services claude --all
./dev-docker models codex --service CONNECTION_ID
./dev-docker configure codex --service CONNECTION_ID --model MODEL_ID
./dev-docker status
./dev-docker run codex
./dev-docker history codex --json
./dev-docker restore codex SNAPSHOT_ID --yes
```

将 `CONNECTION_ID` 换成 `services` 第一列的实例 ID，将 `MODEL_ID` 换成该实例提供的模型。Claude Code 和 Antigravity 分别用 `claude` 和 `agy` 替换 `codex`。运行前用 `status` 核对部署、连接实例和模型。再次 `configure` 可切换，`history --json` 的每条记录含原实例和模型。标准输出保留列表数据，空列表的操作提示写入标准错误。

模型列表返回 HTTP 401 或 403 时，先用 `services` 确认账号还能读取连接。若可以，检查 Agent Key 的服务范围和供应商密钥的分组。分组失效时，请在 NyxID 更新对应连接，再读取模型列表。只在 NyxID 本身拒绝登录凭据时重新登录或更换环境变量中的密钥。

登出、替换全局设置、更换已有模型或恢复模型、切换 NyxID 部署、更新共享工具、开启工具自动更新都需要确认。TUI 的默认选择是 **Cancel**，交互式 CLI 可直接回车取消。脚本需显式传 `--yes`。

脚本可以通过 `NYXID_TOKEN` 注入已有的 Agent Key，自托管部署同时设置 `NYXID_BASE_URL`。Docker 启动器会将这两个环境变量传入容器。未提供 Agent Key 时，应用使用当前环境保存的设备登录状态。成功时返回 0，参数错误返回 2，操作失败返回 1，运行客户端时传回客户端退出状态。非交互环境省略参数会输出帮助。

## Docker 开发与验收

打开源码根目录的 [Test Docker.command](Test%20Docker.command)，用上下键选择，回车启动，Esc 取消。每次都使用新的本地 NyxID、用户目录和项目。第一项只测本地服务。第二项验证 Codex 回复。第三项 **Codex skill goal** 用 Lean4Human Auto 样本验证多行目标和技能加载，结束后自动回收，不参与真实科研。后两项使用已有的 Codex 供应商配置，可能计费。详见[配置要求、脚本入口与验收边界](docs/local-nyxid.md)。

Linux 默认 Docker 套接字不可写时，可在菜单选择已有的免密 sudo 授权。此选项会以 root 运行 Docker 和 Compose，默认取消，仅用于可信检出。

需要在 Rust 容器里直接编辑或构建源码时，可在源码根目录运行以下命令。它会把本机当前目录挂载到容器的 `/work`，在这里修改文件会同步改动本机源码。

```sh
docker run --rm -it --mount "type=bind,src=$PWD,dst=/work" -w /work -e CARGO_TARGET_DIR=/tmp/nyx-target rust:1.94-bookworm bash
```

在 Docker 宿主机的源码根目录分别启动禁网验收与联网验收。

```sh
sh scripts/docker-test.sh
sh scripts/docker-live-test.sh
```

验收在容器内以普通用户运行。离线场景覆盖真实伪终端选模、CLI 状态、失败恢复、回环适配和生产目录哨兵。联网场景下载安装真实厂商程序，测试端点核对客户端发送的模型、路径和认证信息。

[详细设计与交付顺序](docs/roadmap.md) · [GitHub 里程碑](https://github.com/ChronoAIProject/nyx-llm-cli/milestone/2)

## 发布 CLI

维护者可在 GitHub Actions 的 **CLI in Docker → Run workflow** 选择待发布分支，取得包含三个原生二进制、安装脚本及 SHA256SUMS 的 `nyx-llm-release` 工件。正式发布时，将 `vX.Y.Z` 标签推送到与 Cargo.toml 的 `package.version` 对应的提交。工作流通过 Docker 验收、核对标签和校验文件后创建 GitHub Release。Linux 二进制在对应架构运行，macOS arm64 二进制在 Linux Docker 交叉构建。

逐版本发布顺序、用户场景矩阵、各平台验收边界和回退操作见[发布计划](docs/roadmap.md#v032-发布计划)。

[终端交互路线图与功能验收清单](docs/roadmap.md#v040-终端交互与逐项验收)
