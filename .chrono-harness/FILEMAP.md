# 产品开发与验收登记

Rust 双入口、身份、客户端隔离及交付分别由本仓 #10–#13 跟踪。所有产品变更使用 Docker 内的开发工具。产品验收的正式入口为下表两个宿主脚本，CI 调用相同文件。

| 文件 | 负责方和输入 | 实际使用方、操作与依赖 | 验证与成本 |
| --- | --- | --- | --- |
| Cargo.toml | 本仓，Rust 单包和依赖 | Cargo 构建 CLI、TUI，以及 Rust 验收程序 | 两个 Docker 入口，首次下载成本随平台变化 |
| Cargo.lock | Cargo，依赖解析结果 | Docker 内以 --locked 固定依赖 | 两个 Docker 入口 |
| src/main.rs | CLI，argv、TTY 属性 | 分派状态、工具、NyxID 和启动操作，传回退出码 | 离线 CLI 与 PTY |
| src/project.rs | 项目目录，用户路径、Git 地址 | start 和 open 复用目录校验与 Git 克隆，供 launch 设置客户端工作目录 | Rust 单测和离线 PTY，Git 命令使用 mock。网络成本未知 |
| src/ui.rs | 终端，按键、尺寸、当前目录与请求状态 | 默认启动按部署自动连接并交给客户端。登录和供应商页面分别按 5 秒、3 秒检查，退出后停止。tui 保留手动管理 | 离线终端和渲染检查 |
| src/tools.rs | 工具管理，用户 PATH、安装位置和官方安装器 | 查找用户已有 CLI，缺失时安装，按安装来源更新 | 离线隔离检查，联网实际安装，耗时随供应商下载变化 |
| src/nyx.rs | 身份与连接，部署地址、应用 profile、NyxID 输出 | 首次授权、恢复请求、连接创建和发现 | 边界单测和官方 NyxID 联网验收 |
| src/profiles.rs | 原生配置，当前用户设置、导入文件和命名档案 | CLI 与 TUI 进行备份、切换、恢复及临时启动 | Docker 单元及终端验收 |
| src/state.rs | 私有数据，用户选择与更新策略 | 原子写入、锁、历史和恢复 | 离线状态及并发边界 |
| src/launch.rs | 客户端启动，当前选择、原生档案、argv 和全局命令 | Codex 的 Responses 配置，Claude 及 agy 会话期网络适配 | 离线转发检查，联网厂商请求 |
| src/platform.rs | 本仓平台适配，agy 的 Gemini 请求、已选模型和 NyxID Chat 响应 | src/launch.rs 在显式平台选择下转换文本及工具对话，依赖 serde_json 与 ureq | Docker 离线协议验收，成本随消息大小变化 |
| dev-docker | Docker 开发启动器，仓库和 Docker 引擎 | 宿主启动 Rust 应用，命名卷保存 HOME 和工作目录 | 镜像启动 |
| Dev Docker.command | macOS 双击开发入口 | 将参数转交同目录的 dev-docker | Docker 应用与原生终端交互分别核实 |
| Dockerfile | 构建、运行和验收镜像 | Docker 宿主，根据目标复制锁定候选及对应验收程序 | 两个 Docker 入口 |
| .dockerignore | 镜像输入白名单 | Docker 客户端只传构建源码和验收文件 | 镜像构建 |
| scripts/docker-test.sh | 本仓离线验收入口，候选树和 Docker | 构建 offline 目标，在普通用户、禁网、只读根与临时 HOME 下执行 | 退出 0 为通过，非 0 保留原错 |
| tests/terminal.rs | CLI / PTY 验收，临时 HOME、本地 NyxID | 读取实际产品状态，比对生产哨兵并操作 TUI | 由 offline 目标运行 |
| scripts/docker-live-test.sh | 本仓联网验收入口，候选树和 Docker | 一次性普通用户，允许下载官方客户端并运行验收 | 退出 0 为通过，非 0 保留原错 |
| Test Docker.command | 本地验收菜单，终端选择与当前 Docker 端点 | 调用 scripts/docker-nyxid.sh，默认 Linux 套接字不可写时提供可选免密 Docker，取消不启动容器 | 本机终端，成本未知 |
| scripts/docker-nyxid.sh | 本仓本地验收入口，Docker Compose、可选 Codex TOML 和显式选择的系统 Docker 免密 sudo | 生成项目和启动凭据，调度容器，退出回收 | 成功 0，参数错误 2，失败非零，首次构建耗时未知 |
| compose.nyxid.yml | 本仓本地验收，固定 MongoDB、NyxID、Dockerfile | 为客户端提供临时副本集与本地服务，健康检查后接入 | 每次新建，耗时未知 |
| examples/nyxid.rs | 本仓本地验收，Rust、上游 HTTP 合同及可选 TOML 标准输入 | 配置一次性身份、服务与授权，验证隔离、异常及接口时延 | Rust 边界测试和本地验收，不在 CI 读取凭据 |
| scripts/nyxid-client.sh | 本仓本地验收，临时凭据和客户端 | 在独立目录使用 nyx-llm 发现、配置和调用模型 | 真实请求仅显式启用，计费未知 |
| examples/nyxid/goal.rs | 本地验收，官方技能发行、Codex 标准输入输出协议和目标样本 | examples/nyxid.rs 在 --skill-goal 下调用，核实版本、会话、目标及模型回复 | provision 构建时运行 Rust 模拟测试，现场实测计费未知 |
| tests/skill-goal.txt | 用户提供的多行中文用例 | examples/nyxid/goal.rs 编译时读取，限本地验收镜像 | 随上项验证 |
| docs/local-nyxid.md | 本仓本地环境使用与架构说明 | 维护者按入口复现验收和回收 | 对照实际操作 |
| tests/live.sh | 联网场景次序，空 HOME、生产哨兵 | 安装、重复安装、更新，运行身份与厂商请求验收，核对原文件 | 由 live 目标调用 |
| tests/identity_journey.rs | 官方 NyxID 发行物、回环授权服务 | 验证拒绝、过期、原请求恢复、凭据归属与撤销 | 仅现场联网镜像调用 |
| tests/vendor_journey.rs | 三个官方客户端、回环模型服务 | 核对所选协议、实例、模型及鉴权 | 仅现场联网镜像调用 |
| .github/workflows/nyx-llm-cli.yml | GitHub push、PR 或手动运行 | 与本地同入口验证候选 | 各作业使用 workflow 的时间上限 |
| README.md | 使用说明 | 首次配置和脚本用户 | 对照实际 TUI、CLI 和数据目录 |
| docs/roadmap.md | 设计和里程碑 | 实施者、维护者按 issue 验收交付 | 最终结果进入对应 GitHub 事项 |
| packaging/build-macos.sh | macOS 下载包，锁定的 Rust 及带 SHA-256 校验的 Zig | Ubuntu Docker 交叉构建 Apple Silicon 程序，并打包终端启动器 | Mach-O、最低系统版本、依赖、签名和包内权限静态检查。GitHub Actions 工件保留 30 天 |
| packaging/Nyx LLM.command | 原生 Mac 包的 Finder 入口 | 建立产品私有工作目录，然后执行同包的 Rust 程序 | ZIP 内权限和解包行为 |
| packaging/bundle.py | ZIP 打包与权限校验 | 构建脚本调用 Python 标准库打包两个可执行文件并回读 ZIP | 与下载包一起在 Docker 内验收 |
| install.sh | 原生用户安装器，版本发布文件与 SHA256SUMS | 终端安装解锁后自动启动，非终端只安装。启动时检查更新、手动升级 | Docker 内运行模拟 Release 的安装测试 |
| tests/test_install.py | 安装器回归，临时用户目录和模拟下载 | Docker checks 镜像验证安装和升级的实际文件状态 | 随离线验收执行 |
| .github/workflows/nyx-llm-cli.yml | 发布维护者，版本标签、Cargo 清单、Docker 验收、三个原生二进制 | 手动运行提供预览工件，推送版本标签后发布 GitHub Release | 两个 Linux 架构原生执行，Mac 二进制在构建容器内静态校验 |
| packaging/accept-linux-release.sh | 已组装的安装器、完整清单、本平台发行物和上一个公开版本 | release CI 在两个 Linux 架构的普通用户 Docker 中验证安装、升级和配置往返 | 每架构一个禁网容器，墙钟成本由对应作业报告 |
| packaging/publish.sh | 已验收的五个发行文件、提交和标签 | GitHub Release 草稿恢复、下载比对及公开版本核验 | 每次发布下载草稿和公开资产各一次 |
| tests/test_publish.py | 模拟 GitHub 草稿与已公开资产 | Docker 检查发布脚本的中断重入、字节比较和公开版本保护 | 离线验收，隔离目录 |
