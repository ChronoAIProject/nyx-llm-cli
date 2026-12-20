# Rust 终端应用设计与交付路线图

## v0.5.0 从终端安装到项目启动

[路线图 #68](https://github.com/ChronoAIProject/nyx-llm-cli/issues/68) 针对首次安装后仍需手配 PATH、寻找登录页和切换工作目录的开发者。基线 6819cde 的原生程序对 `start` 和 `open codex .` 都返回 2。

```text
#69  install.sh -> release SHA256SUMS -> native launcher -> user PATH (opt in)
           |                                      |           | uninstall
           | open later                           | open now  v
#70        +----> start <-------------------------+       restore shell
                    | new or pending -> NyxID URL + QR -> resume
                    | saved identity <-----------------------+
                    v
                 client -> saved selection / connection -> model
                    |                                      |
#71  open ----------+--------------------------------------v
                    project -> existing folder / git clone -> child cwd
                       | failure                    | success
                       v                            v
                 keep caller cwd           isolated client -> exit code
#72  PTY + mock boundaries -> Docker checks -> dev -> tag -> public installer
```

安装器负责当前用户的命令入口和 PATH。启动器持有的更新锁不能跨越首次启动的交接。登录使用按部署保存的 NyxID 请求。终端只把同一个公开授权地址交给二维码和浏览器。取消或重试不得重复签发待批准请求。

模型选择沿用原有确认、快照与隔离 HOME。项目目录只属于本次启动，目录浏览和 Git 克隆都保留宿主当前目录。Git 使用用户自己的认证渠道，禁止把 NyxID 令牌交给 Git。已有目标即使为空也不作为克隆目录。失败时保留已有项目和非空结果，用户可检查后换名重试。日常 `open` 读取当前模型，原有 `run` 继续透传厂商参数。

按子 Issue 验收。先在临时 HOME 核对命令冲突、重复安装、撤销和用户后续编辑。再用伪终端核对登录、选模、目录、克隆失败与客户端退出。用同机同一命令记录多次启动墙钟时间，单列网络、平台与发行边界。Linux 验收已组装的发行物，Apple Silicon 交叉构建检查架构和签名，实际 Mac 交互另列证据。

## 使用者和验收场景

新用户打开一个可执行文件，用方向键和回车完成安装、NyxID 设备授权、连接模型服务、选择模型和启动。用户只在官方页面批准身份或提供自己已有的供应商授权。自动化使用同一二进制的子命令。已有生产环境的用户需要能同时使用原来的 Codex、Claude Code 和 Antigravity。

基线为 dev 的 81d04aa。旧版 #1–#5 已交付安装、协议筛选、配置历史、启动和 Docker 验收。此次重写改变操作方式和配置归属。旧版需要手工建连接、生成 Agent Key、输入编号并改写共享配置。v0.2 曾在应用状态目录安装私有副本。v0.3 按当前 shell 的 PATH 选择工具，原生设置和 NyxID 模型选择各有自己的操作入口。

## 界面与数据流

### 从首次登录到日常切换

下表面向同时用菜单和脚本的开发者。首个成功结果是从所选连接收到客户端回复。按用户可能遇到的阻碍安排验收，每行先给起点，再列出操作和可观察结果。

| 起点与顾虑 | 操作 | 验收结果 |
| --- | --- | --- |
| 第一次登录，浏览器批准中断 | 从 NyxID 登录，分别模拟临时失败、拒绝和过期，再按回车 | 临时失败可继续原请求。拒绝或过期后退出旧设备码页，可重新登录 |
| 两个连接同名，担心用错实例 | 选择第二个实例，分别用 Codex、Claude Code、Antigravity 发送请求 | 回环服务只接受带一次指定实例参数、正确模型和鉴权的请求，客户端显示指定回复 |
| 一个终端仍在运行，另一个要换模型 | 保持会话，切换再恢复模型。另在菜单停留时从 CLI 换模型 | 设置写入不等会话结束。旧菜单先刷新供用户核对，再次启动使用新选择 |
| 工作和个人部署来回切换 | A 上选两个模型，切到 B 配置，尝试恢复 A 的记录，再切回 A | B 拒绝跨部署恢复。两个部署分别保留自己的当前模型和历史 |
| 原生设置链接失效，需要先工作 | 列出档案并用已有档案临时启动 | 列表提示备份失败，仍能选用档案。全局配置保持原样 |

同名连接由联网验收中的本地测试服务判定。真实上游回复单独走[本地 NyxID 的 Codex 流程](local-nyxid.md)。账户持有人在默认部署上批准登录另行核实。

| 操作 | 输入与界面 | 实际负责方 | 可观察结果 |
| --- | --- | --- | --- |
| 首次打开 | TTY，英文全屏工具列表 | Rust、Ratatui 和 Crossterm | 方向键高亮，回车操作，Esc 返回，窗口缩放后重绘 |
| 管理工具 | 选择 NyxID 或三款厂商 CLI | 当前 PATH，其次为 ~/.local/bin，缺失时使用官方安装器 | 显示直接运行的可执行路径。为当前用户安装之后，其他终端也能使用同一个工具 |
| 登录 | 首次配置，或手动打开账户页 | NyxID 设备授权，独立 profile | 屏幕显示地址和分开的设备码，批准后可读取连接。可回到同一请求继续 |
| 连接 | 已授权账户里的连接，或首次添加 | NyxID 官方连接页面 | 选供应商，打开网页授权，回到列表重新读取连接 |
| 选择模型 | 连接实例 ID、协议、模型列表 | 本应用读取 NyxID | 区分同名实例，未公布模型时可在表单输入 ID |
| 恢复模型 | 应用内的 NyxID 模型选择及其历史 | Rust 状态层 | 相同选择幂等，失败前保留上次选择，可恢复前一次模型 |
| 启动 | 当前选择、用户参数、当前工作目录 | 已安装的官方客户端 | 厂商接管终端，退出后返回界面，脚本可读取子进程退出码 |

CLI 帮助、运行提示、错误和全屏菜单统一使用英文。连接名称和模型 ID 按原值显示。CLI 解析后直接进入操作层。TUI 维护页面、焦点和返回栈，调用相同的 Rust 方法。使用 NyxID 模型启动时沿用厂商专属的会话环境。命名配置的一次性启动使用全新的临时 HOME。Codex 使用 Responses provider 直接连接 NyxID。Claude 和 agy 需要适配版本前缀及鉴权头，使用仅在子进程存活时运行的回环适配器。会话、对话、工具调用和模型执行由厂商产品处理。

## 身份、存储与失败恢复

- NyxID 官方设备流程保存登录秘密。本应用保存请求句柄，按部署地址隔离 profile，重入时继续原请求。拒绝或到期后才允许启动新的请求。
- 凭据只进入需要它的请求或子进程，脚本可显式注入 NYXID_TOKEN。连接 URL 须与选中的 NyxID 部署同源，HTTP 只用于本机测试或自托管回环地址。
- 数据根使用 NYX_LLM_STATE_DIR 或用户私有状态目录。命名设置、自动备份、安装收据、部署专属登录和模型历史存放在此处。公开可执行入口位于用户的 ~/.local/bin；已有外部安装继续由原安装来源维护。命令参数通过 argv 传递。
- 配置变更在文件锁内，临时文件与目的文件同卷并原子替换。按工具保存模型选择历史。恢复模型选择只修改应用状态。显式切换或恢复原生配置会写对应的厂商主文件，并事先保存撤销所需的原件。
- TUI 在退出、错误和移交前恢复终端。授权网址和用户码分别展示，支持另一台设备完成授权。缺少网络或访问权限时保留原选择并显示下一步操作。

## v0.3 全局 CLI 与原生设置

| 用户操作 | 输入、状态和失败处理 | 验收 |
| --- | --- | --- |
| 检测或安装 | CLI、TUI、设备登录和启动共用同一查找顺序。PATH 中的首个可执行优先，包含符号链接；其次查用户安装目录。遇到同名的不可执行文件时安装会说明冲突。 | PATH 含两个同名命令时运行第一个。已安装的命令直接复用。以普通用户从空目录安装后可通过 ~/.local/bin 调用。 |
| 备份和导入 | 备份记录主设置的原始字节、权限或缺失状态。导入接受用户选定的文件。命名档案在用户私有目录保存，已占用的名字提示换名。 | 已有注释、换行和权限能在切换后还原。文件缺失与空文件分别恢复。 |
| 切换和恢复 | 在工具级文件锁内读取当前文件并持久化撤销档案，再同卷原子替换。设置文件为符号链接时更新其现有目标。 | 已存在的登录文件完整；并发切换均能还原各自前一份设置。重复提交同一切换能找到原备份。 |
| 临时启动 | 选档案后通过同一 PATH 程序，在调用者的工作目录交接终端。临时 HOME、XDG 路径和三款客户端的配置目录指向本次会话，退出时清理。 | CLI 参数及退出码透传。客户端可写会话设置，用户全局主文件的字节保持原值。 |

Codex 管理 `CODEX_HOME/config.toml`，默认位于 `~/.codex`；Claude Code 管理 `CLAUDE_CONFIG_DIR/settings.json`，默认位于 `~/.claude`；Antigravity 管理 `AGY_CONFIG_DIR/settings.json`，默认位于 `~/.gemini/antigravity-cli`。登录文件和钥匙串继续归厂商管理。一次性启动继承 shell 导出的凭据，项目级配置仍由厂商从当前项目读取。设置文件中的内嵌凭据随原始字节一起备份。

## 开发顺序和交付条件

| 顺序 | GitHub 事项 | 前置与负责范围 | 通过条件 |
| --- | --- | --- | --- |
| 1 | [#10 双入口](https://github.com/ChronoAIProject/nyx-llm-cli/issues/10) | 固定基线，建 Rust 单包和 Docker 开发环境 | TTY 画面可操作，非 TTY 可脚本化 |
| 2 | [#11 首次使用](https://github.com/ChronoAIProject/nyx-llm-cli/issues/11) | 双入口接入官方 NyxID v0.78 设备登录和连接能力 | 从空 HOME 到选中连接，有拒绝、过期和重新进入的路径 |
| 3 | [#12 工具隔离](https://github.com/ChronoAIProject/nyx-llm-cli/issues/12) | 工具管理可与登录独立开发，配置时汇合 | 三个客户端按选中模型启动，重复选择和恢复可验，现役 CLI 哨兵完整 |
| 4 | [#13 Docker 交付](https://github.com/ChronoAIProject/nyx-llm-cli/issues/13) | 依赖前三项 | 普通用户离线验收、联网官方安装验收、真实终端交互及远端检查分别记录 |
| 5 | [#30 用户级工具和配置档案](https://github.com/ChronoAIProject/nyx-llm-cli/issues/30) | 将已有工具检测接入实际启动，完成档案存储，再接入 CLI 和 TUI | Docker 普通用户通过 PATH、真实终端、档案往返和厂商安装验收后，通过标签发布原生安装文件 |

开发镜像只挂载仓库，独立 HOME 和工具链缓存。验收镜像复制候选，禁网投入离线用例，联网容器只接触临时用户和测试凭据。真实账户批准需账号所有者参与，模拟结果和真实供应商验收分别登记。切换前保留旧版 Git 修订及旧快照，有回归时可使用旧版本恢复其原先管理的配置。

[NyxID 登录契约](https://github.com/ChronoAIProject/NyxID/blob/v0.78.0/docs/site/cli/getting-started/authenticate.md) · [连接流程](https://github.com/ChronoAIProject/NyxID/blob/v0.78.0/cli/src/commands/connect.rs) · [里程碑](https://github.com/ChronoAIProject/nyx-llm-cli/milestone/2)

## 接口与状态合同

| 场景 | 共同操作 | 失败与恢复 |
| --- | --- | --- |
| 设备授权 | 在部署专属 HOME 调用官方 login --agent-key --no-wait 获取带授权偏好的网址和独立设备码，界面可显示网址二维码 | TUI 用户点继续时取一次结果；脚本 resume 可阻塞等待。拒绝或到期清除对应句柄，网络错误保留原请求 |
| 首条连接 | 向当前部署提交所选目录服务，打开返回的 hosted link，完成后读取 /api/v1/keys | 权限不足时显示错误，既有选择保留；重新读取只拉取列表 |
| 连接适配 | 按可用凭据和协议筛选实例；模型读取限定到同源代理地址 | 缺模型清单时允许手动填写；跨源或重定向拒绝转发凭据 |
| 持久化 | 每个厂商一份应用 settings.json 保存当前连接、模型、历史和更新开关；安装收据只允许更新由应用安装且仍匹配的用户级入口 | 同一工具使用文件锁；安装候选先执行 --version，失败时旧副本仍可用；重复选择保留原记录 |
| 进程交接 | 调用者工作目录、与启动模式对应的 HOME、参数数组；每个进程独享的模型及认证参数 | TUI 恢复前台终端，CLI 转交退出状态；中继退出即结束监听 |
| 生产目录保护 | Docker 验收先放入已有可执行文件、账号文件、厂商设置和 shell 启动文件 | 安装、更新、发请求后逐个比较 SHA-256；任一不同则验收失败 |

真实账户保留浏览器批准和第三方凭据授权。验收使用官方客户端和模拟账号响应，分别核对真实请求、错误处理和落盘边界。各文件的负责范围及执行入口见[产品验收登记](../.chrono-harness/FILEMAP.md)。

## v0.3.2 发布计划

基线为已发布的 v0.3.1（`c2c0e10`）。交付对象为在 Linux 或 Apple Silicon 终端首次安装、已有全局 CLI、已有 NyxID 账户及从旧版升级的用户。Docker 用户使用容器内的 PATH、HOME 和工作卷。维护者通过同一发布流水线交付 Linux x86_64、Linux arm64、macOS arm64、install.sh 和 SHA256SUMS。任务索引见 [#34](https://github.com/ChronoAIProject/nyx-llm-cli/issues/34)。

### 执行顺序、依赖与退出条件

| 阶段 | 负责人及输入 | 可交付结果与进入下一步的条件 |
| --- | --- | --- |
| 1. 固定基线 | 发布维护者，v0.3.1 标签、公开安装包及现有检查 | 在 Docker 普通用户目录重现具体失败。记下版本、入口、退出状态、实际文件以及预期结果。记录尚无复现的用户报告。 |
| 2. 并行修复 | [安装器 #38](https://github.com/ChronoAIProject/nyx-llm-cli/issues/38)、[设备授权 #36](https://github.com/ChronoAIProject/nyx-llm-cli/issues/36)、[官方客户端 #35](https://github.com/ChronoAIProject/nyx-llm-cli/issues/35)、[正常回复 #41](https://github.com/ChronoAIProject/nyx-llm-cli/issues/41)、[Codex 相对路径 #40](https://github.com/ChronoAIProject/nyx-llm-cli/issues/40) | 安装和升级可恢复，Docker 能交接授权页，三款 CLI 各有一个可观察的命名设置效果。安装器以调用者工作目录解析 CODEX_HOME。各项独立复验后集成。 |
| 3. 候选验收 | 发布维护者，[发行物 #37](https://github.com/ChronoAIProject/nyx-llm-cli/issues/37)，所有修复的集成提交 | 在隔离 Docker 执行下表用例。用 workflow_dispatch 在候选分支组装发行物，运行与标签相同的双架构安装验收。修复失败后重验受影响的候选。 |
| 4. 合并与打标 | 负责仓 dev、已验候选 SHA、Cargo 版本 | 通过 PR 必需检查并核对落地树，确认版本标签空闲，将标签指向已核实的提交。已使用标签保留原提交。 |
| 5. 发布与核验 | 标签工作流，两个 Linux 架构验收结果和 macOS 包检查 | 核对标签与 Cargo 版本、五个文件与验收字节一致后发布草稿。通过公开下载入口实际安装，验证从上一个稳定版升级、CLI 选择和配置恢复，回填 Issue。 |

### 用户场景与验收矩阵

| 场景 / 目标平台 | 验收入口 | 可观察通过条件 |
| --- | --- | --- |
| PATH 中有或没有 NyxID、Codex、Claude、agy；用户没有 root | 离线 CLI/PTY、联网官方安装 | 发现首个可执行路径；已有外部安装保持原来源。缺失时装入用户目录，同名冲突给出错误。重复安装和由应用管理的更新能启动。 |
| CLI 和全屏 TUI，首次使用与重新进入 | 离线终端、联网身份旅程 | 方向键可完成操作。设备码、回到原授权请求、取消/过期、暂时网络错误可区分。容器打开宿主浏览器和无法打开时的手动入口均有验收。 |
| 连接、选择和恢复模型 | 离线接口与 PTY、官方 NyxID + 测试部署 | 按协议及实例选连接。初次添加打开所选供应商的填写页，返回后读取连接。恢复先前模型和重复选择验证持久状态。 |
| 备份、导入、全局切换和撤销 | 离线 Rust/PTY、组装后的 Linux 安装包 | 保留用户设置字节、模式、合法的符号链接及原来缺失的状态。覆盖并发切换和重试，撤销读回切换前的原件。 |
| 当前工作目录中单次启动指定配置 | 离线进程测试、联网官方客户端 | 使用同一个 PATH 可执行文件，透传参数、退出状态并清理会话。客户端从档案读取可区别于全局配置的设置，最终全局设置与原件相同。 |
| NyxID 路由模式 | 三款真实客户端 + Docker 回环测试服务 | 核对协议、模型、路径和授权，要求测试服务返回的指定文本出现在客户端输出中，进程正常退出。此检查的终点为本地测试服务。生产上游推理按有授权且服务可用的部署另记；本次 Gemini 真实上游按用户要求跳过。 |
| 普通用户安装、更新、故障恢复 | Docker 安装器用例、双架构包验收 | 可从空目录安装、从前一公开版升级；已有设置可恢复。损坏下载、离线启动、同版修复、安装中断可重试。运行中的客户端受现有锁保护。 |
| Linux 原生产物 | x86_64 和 arm64 原生 Linux runner 上的 Docker | 校验编译出的文件和组装清单；把候选安装脚本和真实二进制交付给普通用户，在两个独立 HOME 中分别首装及升级。 |
| macOS arm64 | Linux Docker 交叉构建与包检查、安装器平台选择用例 | 校验 Mach-O 架构、最低系统版本、签名和包权限。Darwin 内核上的实际终端、Finder、Keychain 交互需单列实测结果；当前 Docker 流程只提供静态和平台选择证据。 |
| 标签、草稿、公开资产及恢复 | 发布工作流与发布后 Docker 复验 | 草稿完整比对后公开；失败重跑可继续同一草稿。已公开版本比对文件和提交。用户从 latest 获取的安装入口与发布资产一致。 |

每次验收使用案例所列的真实终点。Docker 的回环认证数据、模拟下载、真实厂商发行物、在线 GitHub 发布和实际生产推理分别记录。首次失败记录保留到相关修复和验收完成。可在发布 Issue 中从检查链接追到对应的固定提交和平台。两个日常 Docker 入口及文件所有者见 [验收登记](../.chrono-harness/FILEMAP.md)。

### 发布失败与回退

标签前失败时修复所属组件并重新生成候选。有上游嫌疑时，固定厂商或 NyxID 版本，用相同配置在 Docker 直接调用官方入口；确认上游也复现后，在其负责仓登记并修复，再用修复后的固定版本重验消费者。无法证实归属的场景保留原始现象。

上传或发布失败先读取同一标签的远端 release 和文件状态，再恢复草稿。公开后若有回归，保留可复查的标签和资产，发布修正版本。需要立即恢复工作的用户可从上一稳定版本页面下载本平台二进制及 SHA256SUMS，比对校验值后运行旧二进制，保留现有档案和全局 CLI。用该版本的 profile restore 还原已备份的设置，再验证用户原入口。维护者在路线图 Issue 记录受影响平台、恢复版本与验证结果。

## 自动启动与网页恢复

[路线图 #80](https://github.com/ChronoAIProject/nyx-llm-cli/issues/80) 从“客户端在当前目录启动一次并传回退出码”倒推。入口需要当前部署的模型快照。快照来自已有选择或首次发现。发现前需要有效授权。安装和网页请求都有副作用，自动刷新只读取现有请求，明确过期才换新。

```text
install.sh -> start / interactive default -> ui.rs
        +-- nyx.rs -> device grant -> retry original action
        |              + expired -> replace URL, code and QR together
        |              + denied  -> stop
        +-- keys + models -> state.rs -> snapshot -> launch.rs -> cwd + exit status
                + missing -> browser form -> status / keys -> discover again
                + incompatible or changed -> explain and preserve saved choice
tui -> tools / guided setup -> explicit changes and project selection
```

| 交付与依赖 | 判定 |
| --- | --- |
| #81 身份恢复 | 核对部署、请求 ID、退出码和错误码。临时错误保留原请求，成功后只恢复原操作。 |
| #82 连接发现 | 过滤协议、权限与凭据，再按实例和模型 ID 决定首选。已有快照在设置锁内复核，禁止自动覆盖。 |
| #83 入口与表单，依赖 #81、#82 | 终端安装、无参和 start 到达同一启动入口。网页批准或保存后自动继续。tui 保留手动选择。 |
| #84 集成验收 | 离线伪终端核对无按键、拒绝、取消和换码，联网入口核对厂商协议，本机 NyxID 测授权、限流和 GET 延迟。证据附在各事项。 |

## v0.4.0 终端交互与逐项验收

起点为 v0.3.2。首次用户要能直接登录、找到现有配置并试用另一份设置。已有账号和多个 CLI 的用户要能在真正生效前取消会影响账户、全局工具或持久配置的操作。脚本继续使用同一操作层。路线图由 [#42](https://github.com/ChronoAIProject/nyx-llm-cli/issues/42) 跟踪。

| 顺序 | 负责人和依赖 | 可观察结果 |
| --- | --- | --- |
| 1. 复现和设计 | NyxID 合同审计与 TUI 专项走查并行 | 固定旧版，分别走首次登录、返回待授权、恢复设置、登出和导入。记录造成额外按键、协议术语、猜文件名和误触的页面。 |
| 2. 登录与浏览器 | [#43](https://github.com/ChronoAIProject/nyx-llm-cli/issues/43)，依赖实际官方客户端的登录输出 | 选择 Sign in 即打开浏览器；预填链接和手工输入码的流程均可继续原请求。浏览器不可用时保留链接和二维码。 |
| 3. 安全变更与设置选择 | [#44](https://github.com/ChronoAIProject/nyx-llm-cli/issues/44)、[#45](https://github.com/ChronoAIProject/nyx-llm-cli/issues/45) | 确认页显示目标和影响，默认 Cancel。进入配置选择时自动保存原件，使用方向键选择档案、目录、文件及操作。同名导入保留原档案。 |
| 4. 验收与发布 | 集成以上三项，在 Docker 创建空 HOME、已有账户和已有工具三类环境 | CLI、键盘旅程、官方客户端及发行包验证后接受候选；核对落地提交、版本标签、实际下载文件和从 v0.3.2 升级。 |

### 用户功能验收清单

| 实际入口 | 验收操作及观察点 | 证据位置 |
| --- | --- | --- |
| 无参数、tui、help、version、status | TTY 首屏、键盘焦点、返回和退出恢复终端；非 TTY 帮助；PATH 顺序、实际执行路径、包版本和当前模型 | tests/terminal.rs、tests/test_install.py、两架构发行包 |
| install、update、auto-update；安装器启动/自更新 | 已有外部 CLI 复用并指回原来源；普通用户安装、重复安装、更新、设置更新开关；启动器离线回退，损坏文件修复 | tests/terminal.rs、tests/live.sh、tests/test_install.py |
| instance、login、resume、logout；NyxID 账户菜单 | 配置部署地址、从工具进入登录、宿主浏览器交接、失败后扫码、查看状态；拒绝、过期、临时失败与恢复；登出前取消及明确确认后的撤销 | tests/terminal.rs、tests/identity_journey.rs、src/nyx.rs、src/ui.rs |
| connect、services、models；供应商表单 | 选官方或 llm.aelf.dev、打开及重新打开表单、回菜单刷新；推荐与兼容协议列表，多个同名实例，读取模型或手动填写 | tests/terminal.rs、tests/identity_journey.rs、src/nyx.rs |
| configure、history、restore、run；模型菜单 | 选择、重复、切换、取消、从历史恢复；启动并返回，传参和退出码；三款官方客户端通过模拟部署收到指定成功答复 | tests/terminal.rs、tests/vendor_journey.rs、src/state.rs |
| profile backup/import/list；设置菜单 | 自动备份并识别外部修改、重复访问、无文件、旧命名档案；选择目录与文件，使用文件名生成标签并解决重名；键盘长列表可达 | tests/terminal.rs、src/profiles.rs、src/ui.rs |
| profile apply/restore/run；档案详情 | 默认取消替换；确认后验证全局字节与撤销原件；临时运行另一份配置后回到应用并保留全局文件。三款官方程序实际读取档案值 | tests/terminal.rs、tests/vendor_journey.rs、tests/live.sh |
| 安装包与发布 | Linux x86_64、arm64 分别用普通用户对组装文件执行首装及升级。发布时比对公开资产，发布后从 latest 复验 | packaging/accept-linux-release.sh、packaging/publish.sh、标签工作流 |

回环测试部署提供可重复的浏览器批准、服务和模型响应。认证现场验收运行官方 NyxID 客户端；CLI/TUI 浏览器测试观察程序交接及恢复。Docker 下的 macOS 交叉包检查覆盖架构和签名。真实账户的人工批准、Darwin 原生终端和真实 Gemini 推理另计。
