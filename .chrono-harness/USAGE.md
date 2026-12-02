# 使用说明

在仓库根目录运行 `mise trust` 和 `mise run harness-setup`。本仓在各分支使用 `stable` 通道。安装器按公开发布时间选择各组件最新正式版，并校验当前平台的 SHA-256。Rust 和 Verus 使用模板登记的配套版本。安装成功后取得的版本和 Linux、macOS SHA-256 存在 `.chrono-harness/state/tool-selection/versions.toml`。检出中的 `.config/mise/conf.d/selected-chrono-harness.toml` 为 mise 提供对应的下载地址。读取 GitHub 分页失败时，安装器退出并保留上次成功的选版。

### 保存各工具的版本选择

本仓通过 Copier 保存工具选择。在干净的 Git 工作区运行以下命令，可将模板更新到指定正式版，并让已选工具跟随最新正式版。

```sh
uvx --from copier==9.19.1 copier update --defaults --vcs-ref v0.1.67 \
  --answers-file .chrono-harness/template-answers.yml -d tool_install_channels=stable
mise run harness-setup
```

升级时核对安装脚本使用的版本解析器、CI Action 和[固定配方](../.config/mise/conf.d/chrono-harness.toml)中的工具版本。提交模板答案和对应的生成文件。用 `mise current` 查看本次实际安装的版本。

在 mise 配置的 `[settings]` 中设置 `disable_tools = ["http:chrono-cache"]` 可停用对应工具，再次运行安装即生效。

首次准备宿主使用 Git、mise 和系统命令。模板会从 origin 识别 GitHub 仓库及其默认分支，再用本次核验过的 `chrono-host-bootstrap` 执行 `prepare-template`。若用户禁用该工具，首次准备仍会从随附配方临时安装一份，校验摘要并在用完后删除。

本仓默认接纳全部上游规则，可在 `.chrono-harness/rules.json` 按 ID 选择。安装后即可从根 [CLAUDE.md](../CLAUDE.md) 阅读本仓选中的规则与追加说明。

用 `mise exec -- chrono-pr pr-reminders` 查看本地提醒，再运行 `mise exec -- chrono-pr pr-status --pr NUMBER --head-sha SHA` 查询 GitHub。

chrono-pr 的仓库和目标分支来自 origin。平台提供的事件或 Git 远端 HEAD 决定默认分支。PR 查询的必需检查与时限可在 `.chrono-harness/pr-policy.json` 配置。

新建 GitHub Issue 即可使用随仓路线图。默认的 Issue 和里程碑工作流跟随本仓默认分支；登记 `.chrono-harness/release.json` 的 `version` 后，路线图可按该版本归集事项。

本地检查使用 runner 保管原件的仓库，可在首次 setup 并提交宿主配置后，从仓库根目录运行以下命令。选装后再次运行 `mise run harness-setup`，将生成的宿主保留策略提交到仓库。

```sh
uvx --from copier==9.19.1 copier update --defaults --vcs-ref :current: --answers-file .chrono-harness/template-answers.yml -d local_check_retention=true
```

若最后一次成功的本地完整检查报告也应到期，在同一条命令加上 `-d 'expire_local_check_slots=[".chrono-harness/state/collection/check.json"]'`，将示例路径换成本仓登记的实际报告路径。默认列表为空。需要长期使用的结果应在窗口内转入持久存储。

## 依赖更新

从绿色按钮新建的仓库每天检查 GitHub Actions，并将更新目标设为仓库当前的默认分支。在 GitHub 仓库设置中开启 **Allow auto-merge**，并为该分支指定实际 PR 状态检查为必需，Dependabot PR 便会在检查通过后自动合并。

CI 使用提交 SHA 固定的安装 Action 准备宿主并读取 PR 提醒。Dependabot 为 `chrono-host-bootstrap` 和 `chrono-pr` 分别提交升级 PR。每条 PR 在 Linux x86_64 和 macOS arm64 验证该次提交配方指定的二进制。其他选装工具在 setup 作业中继续验证所声明的安装通道。

在新仓运行首次 `mise run harness-setup`，提交生成的仓库和分支设置，再调整依赖更新。Copier 的 `dependabot_updates` 接受原生 v2 更新列表。每项使用 `package-ecosystem`、`directory` 或 `directories` 和 `schedule`；例如将现有 `schedule.interval` 从 `daily` 改为 `weekly`。将你要采用的完整列表写入一个 YAML 数据文件，顶层字段为 `dependabot_updates`，然后运行：

```sh
uvx --from copier==9.19.1 copier update --defaults --vcs-ref :current: --answers-file .chrono-harness/template-answers.yml --data-file updates.yml
```

要保留依赖更新 PR 并手动合并，在数据文件中设置 `dependabot_auto_merge: false`。要停用定期版本更新，设置 `dependabot_updates: []`。检查并提交生成的 `.github/dependabot.yml`、`.github/workflows/dependabot-auto-merge.yml` 和模板答案的变更。GitHub 的安全更新可在仓库设置中单独管理。

## 文件检查

机器登记在 [FILEMAP.json](FILEMAP.json)。本仓在原有业务工作流中验证 Docker 离线运行、联网服务与 macOS 安装包。修改已登记的 Rust 源文件时，文件检查按登记调用 `scripts/docker-test.sh`。新增文件漏登时，检查报告给出具体路径。PR 和 `dev` 推送的 `check` 作业使用绿色模板 v0.1.11 的操作诊断格式 `chrono-log/v1`。
