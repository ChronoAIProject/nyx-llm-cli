# Nyx LLM

在英文全屏终端里管理 NyxID、Codex、Claude Code 和 Google Antigravity。用方向键和回车安装工具、登录、连接模型服务、选择模型和启动客户端。CLI 子命令和全屏菜单使用同一份 Rust 程序，界面只提供英文。

## 本机安装

在 Ubuntu（x86_64、arm64）或 Apple Silicon Mac 的终端运行这一行。Linux 程序在 Debian 12 构建，建议使用 Ubuntu 24.04 或更新版本。

```sh
curl -fsSL https://github.com/ChronoAIProject/nyx-llm-cli/releases/latest/download/install.sh | sh
```

1. 第一次询问时，输入 `y` 让当前用户在任意目录使用 `nyx-llm`。无需 sudo。若 PATH 缺少 `~/.local/bin`，安装器会为 Bash 或 Zsh 添加一段设置，新终端生效。当前终端可用 `~/.local/bin/nyx-llm start`。直接回车仅安装到私有目录，以后用 `~/.local/share/nyx-llm-cli/native/launcher start` 打开。
2. 第二次询问时，输入 `y` 立即打开。首次登录会按需安装 NyxID。扫描二维码、点击网址或按 `o` 打开浏览器，在网页批准后回到终端按回车。已登录时直接选客户端。
3. 用方向键和回车选择 Codex、Claude Code 或 Google Antigravity。按提示安装缺少的客户端，选择连接和模型。下次可选 **Use saved model**。
4. 在 **Choose a project** 中选择当前目录、浏览其他文件夹，或选 **Clone a Git repository**，输入 HTTPS 或 SSH 地址并确认新文件夹名。请只打开信任的项目。原生版沿用系统 Git 的全局配置、凭据助手和 SSH Agent。请勿把令牌或密码写进地址。克隆要求本机有 Git 和可用的认证，失败后可以检查目标目录并重试。

### 日常使用

```sh
nyx-llm start
nyx-llm open codex .
nyx-llm open codex ~/work/my-app -- --version
nyx-llm open codex ./new-project --clone git@github.com:owner/repo.git
```

`open` 使用已选模型，只更改客户端工作目录。克隆目标必须是尚不存在的新目录，父目录须已存在。只输入 `nyx-llm` 可进入完整工具菜单。非交互安装沿用 `~/.local/bin/nyx-llm` 入口，跳过提问、PATH 修改和自动打开。

### 撤销与更新

运行 `~/.local/bin/nyx-llm uninstall` 撤销用户命令和安装器添加的 PATH 配置。重新打开终端即可。用户后来写入的其他内容、项目、登录记录、模型选择、厂商工具和私有启动器都会保留。若手动编辑过受管配置段，请先核对安装器的提示。单独应用的厂商配置可通过下文的备份功能恢复。

安装版启动时每天检查一次稳定版更新，可运行 `nyx-llm update` 立即升级，或设置 `NYX_LLM_NO_UPDATE=1` 关闭自动检查。直接下载的独立二进制可加执行权限后运行。macOS 程序使用 ad hoc 签名，构建时在 Linux Docker 中检查 Mach-O 架构、最低系统版本和签名。[版本和校验文件](https://github.com/ChronoAIProject/nyx-llm-cli/releases/latest)

也可从 Actions 下载 Apple Silicon 的双击启动包，解压后打开 `Nyx LLM.command`。[构建工件](https://github.com/ChronoAIProject/nyx-llm-cli/actions/workflows/nyx-llm-cli.yml?query=branch%3Adev)

## Docker 与首次登录

**Docker 用户**可以解压本仓源码。运行 `./nyx-llm start` 进入向导，工作目录和 Git 凭据属于容器用户。需要使用宿主机 Git 凭据时请选择原生安装。在 Mac 上双击源码目录中的 **Nyx LLM.command**，或从本目录打开 `./nyx-llm`，即可进入下述完整菜单。第一次打开会构建应用。使用 Colima 的机器可以由启动器启动专用虚拟机。

1. 选择 **NyxID → Sign in**。程序复用已安装的 NyxID CLI，缺少时为当前用户安装。程序打开浏览器。在网页批准登录，若网页提示输入代码，使用终端显示的代码。如果预填页打不开，可选 **Open manual sign-in page** 并输入界面上的代码。也可以在另一台设备上完成，再回到终端继续登录。
2. 在同一首页选择 **Codex**、**Claude Code** 或 **Google Antigravity**。首次使用时可以安装缺少的工具，已有的工具直接选择 **Set connection and model**。
3. 在连接或模型列表按 `/`，输入名称或 ID 的一部分，用方向键和回车选择。按 Esc 清除筛选。若多协议网关没有出现在推荐列表里，选 **Use other connections with this protocol**。这里也会出现非模型服务，请核对实例 ID 和上游协议。没有模型列表时可用 **Enter model ID** 手动填写。
4. 需要新连接时，选 **Add provider connection → llm.aelf.dev** 或供应商官方端点。在 NyxID 网页保存对应分组的密钥，授权允许访问该服务，然后回到界面选 **Load connections**。没有桌面浏览器时可在手机扫码填写。
5. 从工具页选择对应的 **Launch** 菜单项。客户端退出后回到工具页。之后可在这里切换模型、查看历史、恢复选择或开启每 24 小时的启动时更新。

自托管用户可以在 NyxID 工具页修改部署地址。Docker 内的回环地址指向容器本身。浏览器授权所用的页面地址须能从执行批准的设备访问。

**日常使用**时，工具页的 **Launch** 和 `nyx-llm run` 都通过 NyxID 使用当前部署上次选定的连接和模型。若换到新部署，先选一次模型。切回原部署会找回原来的选择和历史。可以在另一个终端切换模型，正在运行的会话继续使用原选择。若菜单上的选择已过时，启动前会刷新工具页，核对后再按回车。

设备码过期或授权被拒后，回到 **Sign in** 重新申请。遇到临时网络错误，选 **Continue sign-in** 继续同一个请求。

### Antigravity 使用 NyxID 平台额度

在 **Google Antigravity → Set connection and model** 选择 **NyxID Platform**，再选择账号可用的模型。平台按 NyxID 价格单独计费。已有的个人 Google 连接继续使用它自己的密钥。连接失效时，程序会显示错误，只有你主动切换才会改变计费来源。

```sh
nyx-llm services agy
nyx-llm models agy --service nyxid-platform
nyx-llm configure agy --service nyxid-platform --model nyxid/gemini-4-hydrogen
nyx-llm run agy
```

请使用列表中的完整 `nyxid/...` 名称。可用型号、价格与权限取决于当前账号和部署。用 `nyxid models list` 可查看官方 CLI 当前账号的报价，应用的 Agent Key 还须有相应调用权限。

平台模式通过本机中继把 Gemini 文本和函数工具对话转成 NyxID Chat 请求。每轮等平台返回完整结果再交给客户端。暂不支持文件、图片或供应商托管工具。需要原生 Gemini 接口时，选个人 Google 连接。

## 数据与工作目录

启动器使用两个 Docker 卷。**nyx-llm-home** 保存容器用户的工具、配置、登录状态和模型选择，**nyx-llm-work** 提供客户端的持久工作目录。可在这个工作目录克隆项目。启动器不挂载宿主 HOME、Docker socket 或现役 CLI 目录。

原生模式使用当前 shell 的 `PATH` 和工作目录。已有命令直接用于启动和登录。缺少的命令由上游安装器为当前用户安装。Docker 模式查找和管理容器用户的 CLI。用 `nyx-llm status` 查看实际命令路径。工具页显示实际采用的路径。外部安装的工具继续由原包管理器更新，应用为用户安装的工具可在工具页或用 `nyx-llm update codex` 更新。旧版应用内副本保留在原处。

## 备份、切换和临时使用配置

在客户端工具页选择 **Configuration profiles**。打开后，当前设置会自动备份并显示在首项。选择 **Browse for a settings file**，用方向键进入文件夹并选取文件。程序按文件名保存导入的档案，重名时保留两个版本。选中档案后：

- **Apply to global configuration** 先保存当前设置为可恢复的备份，然后替换该客户端的用户配置。之后直接运行厂商命令也会使用新设置。选中备份再应用即可撤回。
- **Launch once with this profile** 从当前工作目录启动同一个 CLI，为本次运行使用临时 HOME 和所选配置。客户端退出后清理临时目录。该进程可使用从 shell 导出的提供商凭据。

若当前设置文件无法备份，档案菜单和 `profile list` 会提示原因，已保存的档案仍可列出并临时使用。替换全局设置前需要先解决备份错误。

配置档案保存 Codex 的 `config.toml`、Claude Code 或 Antigravity 的 `settings.json`。全局操作遵循 `CODEX_HOME`、`CLAUDE_CONFIG_DIR`、`AGY_CONFIG_DIR`；未设置时使用厂商默认位置。档案位于 `~/.config/nyx-llm-cli/rust-v1/` 下各工具的目录，设置文件中自带的凭据也可能包含在档案内。厂商独立账户文件及操作系统钥匙串由各客户端管理。NyxID 连接、模型选择和应用登录仍可从工具页管理。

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

原生安装使用 `nyx-llm`，下例的 `./nyx-llm` 使用 Docker。两种环境分别保存授权和模型选择。应用使用自己的 NyxID 授权，首次登录时请在网页批准终端显示的请求。已有 Agent Key 的脚本可以直接使用下文的环境变量。

```sh
./nyx-llm status
./nyx-llm login --no-wait
./nyx-llm resume
./nyx-llm connect agy --upstream aelf
./nyx-llm services codex
./nyx-llm services claude --all
./nyx-llm models codex --service CONNECTION_ID
./nyx-llm configure codex --service CONNECTION_ID --model MODEL_ID
./nyx-llm status
./nyx-llm run codex
./nyx-llm history codex --json
./nyx-llm restore codex SNAPSHOT_ID --yes
```

将 `CONNECTION_ID` 换成 `services` 第一列的实例 ID，将 `MODEL_ID` 换成该实例提供的模型。Claude Code 和 Antigravity 分别用 `claude` 和 `agy` 替换 `codex`。运行前用 `status` 核对部署、连接实例和模型。再次 `configure` 可切换，`history --json` 的每条记录含原实例和模型。标准输出保留列表数据，空列表的操作提示写入标准错误。

模型列表返回 HTTP 401 或 403 时，先用 `services` 确认账号还能读取连接。若可以，检查 Agent Key 的服务范围和供应商密钥的分组。分组失效时，请在 NyxID 更新对应连接，再读取模型列表。只在 NyxID 本身拒绝登录凭据时重新登录或更换环境变量中的密钥。

登出、替换全局设置、更换已有模型或恢复模型、切换 NyxID 部署、更新共享工具、开启工具自动更新都需要确认。TUI 的默认选择是 **Cancel**，交互式 CLI 可直接回车取消。脚本需显式传 `--yes`。

脚本可以通过 `NYXID_TOKEN` 注入已有的 Agent Key，自托管部署同时设置 `NYXID_BASE_URL`。设备登录用户直接使用应用内的登录状态。成功时返回 0，参数错误返回 2，操作失败返回 1，运行客户端时传回客户端退出状态。非交互环境省略参数会输出帮助。

## Docker 开发与验收

运行 `sh scripts/docker-nyxid.sh` 在本机启动一次性 NyxID Server、MongoDB 副本集和预装客户端，验证授权、模型切换、故障恢复与接口时延。增加 `--codex` 会读取当前用户的 Codex 设置，通过本地 NyxID 发起可能计费的模型请求。详见[本地环境、凭据边界与清理](docs/local-nyxid.md)。

```sh
docker run --rm -it --mount "type=bind,src=$PWD,dst=/work" -w /work -e CARGO_TARGET_DIR=/tmp/nyx-target rust:1.94-bookworm bash
sh scripts/docker-test.sh
sh scripts/docker-live-test.sh
```

第一行用于打开只有项目挂载的开发环境。后两行从 Docker 宿主分别启动普通用户的禁网验收与联网验收。离线场景覆盖真实伪终端选模、CLI 状态、失败恢复、回环适配和生产目录哨兵。联网场景下载安装真实厂商程序，测试端点核对客户端发送的模型、路径和认证信息。

[详细设计与交付顺序](docs/roadmap.md) · [GitHub 里程碑](https://github.com/ChronoAIProject/nyx-llm-cli/milestone/2)

## 发布 CLI

维护者可在 GitHub Actions 的 **CLI in Docker → Run workflow** 选择待发布分支，取得包含三个原生二进制、安装脚本及 SHA256SUMS 的 `nyx-llm-release` 工件。正式发布时，将 `vX.Y.Z` 标签推送到与 Cargo.toml 的 `package.version` 对应的提交。工作流通过 Docker 验收、核对标签和校验文件后创建 GitHub Release。Linux 二进制在对应架构运行，macOS arm64 二进制在 Linux Docker 交叉构建。

逐版本发布顺序、用户场景矩阵、各平台验收边界和回退操作见[发布计划](docs/roadmap.md#v032-发布计划)。

[终端交互路线图与功能验收清单](docs/roadmap.md#v040-终端交互与逐项验收)
