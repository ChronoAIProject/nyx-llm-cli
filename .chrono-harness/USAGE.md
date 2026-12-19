# ChronoAIProject/nyx-llm-cli 工具入口

组件的用途、开发仓库和示例见 [Chrono Harness 用户与开发者入口](https://github.com/chrono-harness/chrono-harness-main)。

开发分支为 `dev`，正式分支为 `main`。本仓选装 `cache`、`ci`、`diagnostics`、`distribution`、`harness`、`host-bootstrap`、`host-release`、`inputs`、`instructions`、`judge-ci`、`judge-cost`、`judge-filemap`、`judge-mixed`、`judge-projects`、`registration`、`judge-routes`、`judge-workflow`、`pr`、`test-git`、`worktree`、`verus`。

[组织协作规范](https://github.com/chrono-harness/chrono-harness-instructions/blob/dev/docs/contributing.md)

首次检出运行 `mise trust` 和 `mise run harness-setup`。本仓通过 [Copier 答案](template-answers.yml) 选择 `stable` 通道。安装器根据 [request.json](installer/request.json) 解析版本，通过 [fetch.sh](installer/fetch.sh) 下载并核对安装工具。安装完成后，setup 绑定仓库和默认分支、刷新规则并链接本仓检查工具。用 `mise current` 查看实际选版。

文件检查的 CI 作业由 [bootstrap.sh](ci/bootstrap.sh) 只安装登记的检查工具及其运行依赖。升级时对照本地选版，更新 [固定配方](../.config/mise/conf.d/chrono-harness.toml) 中这些工具的版本和平台校验值。

安装器查询 GitHub 发行时沿用显式 CI 凭据或本机 `gh` 的 github.com 登录。可运行 `gh auth status --hostname github.com` 核对。没有凭据时，公开查询共用 GitHub 的匿名配额。请勿把令牌写入模板答案或版本文件。

刷新根指南使用 `mise run harness-setup`。`.chrono-harness/rules.json` 可用 `all` 配合 `exclude`，或 `only` 配合 `include` 逐项选择规则 ID，`off` 关闭继承。

运行 `mise exec -- chrono-pr pr-reminders` 查看本地提醒。运行 `mise exec -- chrono-pr pr-status --pr NUMBER --head-sha SHA` 查询指定 PR 的 GitHub 状态。本仓目标为 `dev`，必需检查为 `check`。

## 文件检查

在已提交、干净的工作树运行 `mise exec -- .chrono-harness/bin/chrono-harness check`。本地和 CI 均按 [FILEMAP.json](FILEMAP.json) 选择检查。新增文件漏登或检查失败时命令返回非零，检查报告在 `.chrono-harness/state/collection/check.json`。已登记的 Rust 源码变化会选中 `scripts/docker-test.sh`，需要可用的 Docker 引擎。

[产品工作流](../.github/workflows/nyx-llm-cli.yml) 单独验证 Docker 离线运行、联网服务和 macOS 安装包，交付入口见 [FILEMAP.md](FILEMAP.md)。

要切换项目语言，在干净的工作区运行以下命令选择英文或简体中文。将生成文件和答案一起提交。

```sh
uvx --from copier==9.19.1 copier update --vcs-ref :current: --answers-file .chrono-harness/template-answers.yml --skip-answered --ask language
```

## Verus 能启动，Z3 却无法运行

模板支持固定 Verus 发行包随附的 Z3 求解器。即使系统无法加载 Z3，`verus --version` 也可能成功。Linux x86_64 上，Verus `0.2026.12.06.d8ac11a` 随附的 Z3 需要 glibc 提供 `GLIBC_2.38`，libstdc++ 提供 `GLIBCXX_3.4.32`。本机和 CI 运行环境都要满足这些要求。

查看本项目失败的 Verus 操作的原始 `stderr`。如果加载器报告 Z3 缺少运行库，请换用提供这些库的兼容系统镜像。模板不支持自定义求解器路径。保留环境隔离和固定的发行包。

用相同源码重跑同一检查，确认该项证明实际执行、通过且验证了预期项目。跳过操作或验证数为零都不能证明已经恢复。
