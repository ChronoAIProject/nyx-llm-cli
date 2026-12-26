# 本地 NyxID 验收

在源码根目录打开 [Test Docker.command](../Test%20Docker.command)。用方向键选择，回车运行。首项不连接外部模型。Esc 或 q 在读取配置和启动 Docker 之前退出。运行期间无需输入账号、设备码、模型名或任务文本。

| 选择 | 对应的批处理参数 | 结果 |
| --- | --- | --- |
| Local NyxID only | 无 | 用临时账号检查本地服务 |
| Codex reply | `--codex` | 用已有模型核对固定回复，可能计费 |
| Codex skill goal | `--skill-goal` | 用已有模型检查 Codex 原生目标与技能，可能计费 |

维护者可以在一次性环境里验证客户端如何用 NyxID 授权、选模并调用 Responses。需要本地 Docker Engine、Compose v2、Buildx、OpenSSL、可用的本机 Unix socket 和联网下载权限。首次构建会从上游下载安装器和客户端。请在可信的本机和检出中运行。

在 Linux 上，如果当前 Docker 指向 `/var/run/docker.sock` 且用户没有写权限，菜单会在系统 Docker 和 sudo 可用时提供 **Use passwordless sudo for Docker**，默认取消。仅在信任当前检出时选择它。这会以 root 运行 Docker 和 Compose，配置文件仍由当前用户读取。需要主机已有的免密授权，未获授权时直接失败，不索取密码。显式指定了 Docker 主机或上下文时，菜单保留原来的连接方式。批处理仅在首个参数为 `--sudo-docker` 时使用这个系统套接字选项。

```sh
sh scripts/docker-nyxid.sh
```

默认流程使用虚构的 API 密钥，验证真实服务端、数据库、授权范围、CLI 状态与性能，不调用外部模型。要从当前用户的 Codex 全局设置建立真实连接，运行

```sh
sh scripts/docker-nyxid.sh --codex
```

此模式要求模型只回复 `NYX_LOCAL_OK`。两个真实模型选项都要求当前用户在 Codex 设置里选定顶层 Responses provider、HTTPS base_url、静态 experimental_bearer_token 和可选 x-openai-actor-authorization。不要用其他账户运行脚本，否则 HOME 可能指向另一个用户。使用 profile、环境密钥或账户登录的设置不在此入口的支持范围。解析失败时不会尝试其他供应商。

## 用样本验证技能目标

选择第三项，批处理对应 `sh scripts/docker-nyxid.sh --skill-goal`。每次在容器内的内存盘上创建随机目录，打印这一轮的 HOME 和项目路径。不同轮次不共享技能、登录或目标。全程联网，用于读取 GitHub 公开发行、安装工具和调用模型。无需提供 GitHub 密钥或 Lean4Human 账号。

```text
tests/skill-goal.txt -> Codex thread/goal/set (paused) -> thread/goal/get
                                                                |
GitHub stable tag -> commit + six skill headers -> skills/list   |
                                                      |         |
                                                      v         v
                                                turn/start (skill + goal)
                                                        |
                                              NyxID -> model -> answer
```

测试先装固定的 [2.16.5](https://github.com/the-omega-institute/lean4human-agent-skills/releases/tag/v2.16.5)，启动时和创建目标后各查一次最新的 100 条公开发行。按三段版本号选择更新的稳定版，核对标签提交与同一包的六份技能名和版本。更新失败会报告原因，保留已验证的包继续验收。初次安装失败则退出。两次版本输出分别标为 `Startup` 和 `In-session`。

程序通过 `nyx-llm run codex app-server` 读取原生目标，核对线程、暂停状态和完整中文正文。暂停可避免自动续跑。程序把读回的目标和已发现的技能交给一个明确指定的回合。只读模式下要求模型解释启动规则，核对版本、四类通知、接单条件、更新失败行为和关闭更新的参数。缺少证据或答案不符时退出非零。这个样本不授权生产登录、接单或投稿。真实监听器连接、长期更新和科研成果不在这个回合的验收范围内。

## 数据流与边界

```text
host config.toml (model)   --> stdin --> provision -----> NyxID 0.80.1 --> MongoDB 8 replica
                                              ^               |
                           device code        |               | scoped Agent Key
nyx-llm login --no-wait ----------------------+               v
                                              nyx-llm resume + Codex --> NyxID --> HTTPS provider
```

- [Compose](../compose.nyxid.yml) 固定服务端和数据库的多架构摘要。客户端镜像从本仓 Dockerfile 构建，预装 NyxID、Codex、Claude Code 和 Antigravity。客户端使用本仓的官方安装入口，冷构建时版本会随供应商更新。模型实测只用 Codex。其他厂商的协议验收见 [联网入口](../scripts/docker-live-test.sh)。
- 客户端共享服务端的网络命名空间，保留 CLI 的回环 HTTP 限制。数据库运行单节点副本集，支持初始化事务。MongoDB 未设密码，使用项目专用内部网络。NyxID 前端只映射到本机临时端口，测试结束回收，不挂载宿主 HOME 或 Docker socket。
- [启动脚本](../scripts/docker-nyxid.sh) 在镜像构建完成后才把 `$CODEX_HOME/config.toml`（缺省 `~/.codex/config.toml`）通过标准输入交给容器。[初始化程序](../examples/nyxid.rs) 只将所选上游的连接信息发给本地 NyxID。凭据和敏感请求头由服务端加密保存。全新数据库只有一个写入进程，可直接启用新版加密格式。不要把开发设置用于已有数据库。
- 每次创建管理员和一次性邀请码，再用普通用户配置连接。显式登录和交互登录分别使用独立的 HOME 和 Agent Key。临时普通用户通过本机 NyxID 的批准接口批准两次请求，每把密钥只授权同一个连接。临时文件位于客户端 tmpfs，运行目录不含宿主项目。Docker 管理员能访问运行中的容器，应视为受信任方。
- Compose 使用 `-T`。初始化程序在容器内为 `nyx-llm services codex` 的标准输入和标准错误分配伪终端，单独捕获标准输出。它从终端读取登录地址和设备码，用设备码调用批准接口，等待原命令自动完成。前端映射到本机临时端口，宿主浏览器可直接访问同一授权页面。手机扫码需要把 `NYXID_PUBLIC_ORIGIN` 指向宿主可达地址后再运行。

## 成功与故障

| 检查 | 判定 |
| --- | --- |
| 配置与授权 | 仅一条可用的 Responses 连接，非法凭据返回 401，正确凭据能继续读取 |
| 显式登录 | 两次 `login --no-wait` 输出一致，批准后用 `resume` 恢复原请求并读取连接 |
| 交互登录 | 空 HOME 且无令牌时，`services codex` 在标准错误输出登录地址和新设备码。批准后同一次调用须在 60 秒内退出 0，标准输出只有一行，首列为预期连接 ID |
| 注销与非交互访问 | 注销须报告撤销成功。随后无终端运行 `services codex` 须退出 1，标准输出为空，标准错误包含 `nyx-llm login`，且无 `os error` |
| 正常负载 | 4 个线程各发起 20 次 GET /api/v1/keys，每次请求前等 500 ms。验证响应内容，报告错误数、最近秩 p50、p95、最大值和含间隔的吞吐量。请求时延排除间隔，单位为毫秒 |
| 突发负载 | 连续 40 次请求，仅允许 200 或 429，应观察到限流。1 秒后重新验证授权和响应 |
| CLI | 发现指定实例、设置模型、切换、核对历史并恢复原模型 |
| 真实请求 | 官方 Codex 从启动到退出单独计时。核对退出状态和最终回答，不把单次延迟当作吞吐能力 |

成功退出 0，参数错误退出 2，其他故障非零。健康检查失败时先核对 Docker 资源和镜像。MongoDB 建索引需要足够的文件描述符，Compose 按其建议设置为 64000。遇到 HTTP 409 检查加密写入配置。不要在排障时输出完整配置、响应体或请求头。

正常退出或可捕获的中断会回收本次随机项目的容器、网络、卷及临时客户端镜像。Docker 的公共镜像和构建缓存可复用。强制关机或 SIGKILL 后若有残留，先用 `docker compose ls -a` 确认项目名、归属和使用状态。仅对已确认停止使用的本次项目执行下列清理，将 PROJECT 替换为启动输出里的完整项目名。

```sh
NYXID_ADMIN_SETUP_SECRET=cleanup-only docker compose --env-file /dev/null -p PROJECT -f compose.nyxid.yml down --volumes --remove-orphans --rmi local
```
