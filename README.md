<p align="center"><img src="assets/logo.svg" width="96" alt="OopsHelper logo"></p>

# OopsHelper

原生 GPUI 桌面客户端：浏览 GitHub / GitLab / Gitee 的 Issue，交给本地 [omp](https://github.com/earendil-works/pi) 自动修复，并在确认后一键发布。

[![Build and Release](https://github.com/object-1ve/OopsHelper/actions/workflows/release.yml/badge.svg)](https://github.com/object-1ve/OopsHelper/actions/workflows/release.yml)
[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)

## 功能特性

- **多平台 Issue 浏览**：支持 GitHub、GitLab（含嵌套 group）、Gitee；统一列表合并显示所有已配置仓库的 issue（每行标注仓库来源），按 `Open` / `Closed` / `All` 拉取，支持标题 / 编号 / 作者 / 标签 / 仓库本地筛选与分页加载（每页 50 条，GitHub 自动过滤 PR），展示正文、标签、作者、时间与评论数。
- **定时自动拉取**：左侧栏开启后按配置间隔拉取所有已配置仓库的 issue 第 1 页（统一按左侧状态筛选；默认 60 秒，可在设置「拉取」页配置 10–3600 秒；窗口失焦/最小化时保持相同间隔；403/429 与连续失败按仓库独立指数退避；GitHub/GitLab/Gitee 使用 ETag 条件请求，304 时跳过更新），完整列表返回时替换缓存，远程已关闭或重新打开的 issue 会同步从当前筛选消失，状态栏与左侧栏实时显示距离下次拉取的倒计时秒数，可配合「自动派发」自动处理多个仓库的新 issue。
- **omp RPC 自动修复**：把 issue 派发给本地 `omp --mode rpc`，实时展示工具调用与回复；支持停止、暂停、继续同一会话（`--session-id`）、重启后自动恢复，以及自动派发 open issue。
- **Issue 图片附件**：自动提取正文中的 HTML `<img src>` 与 Markdown 图片，下载后通过 RPC `prompt` 的 `images` 字段随消息发送给 omp（最多 8 张，单张上限 10 MB，支持 PNG / JPEG / GIF / WebP）。
- **发布到代码托管平台**：将 `oopshelper/issue-<N>` 分支合并到主分支，创建并推送下一个 `v*` 标签（触发仓库自身的打包 / 发布 Action），回复 issue（附带 commit hash、标签与 omp 修复总结），并可关闭 issue。
- **批量发布与批量关闭**：勾选多个已修复 issue 一起发布，按仓库分别合并、打标签与推送；也支持批量关闭所选 issue。
- **自动发版**：设置「发版」页可开启 / 关闭自动发版，按「距上次发版间隔」或「待发布 commit 数」任一条件满足时自动批量发布已修复 issue 的仓库，可配置发布后自动关闭 issue；每个仓库单独记录上次发版时间，失败后冷却 5 分钟再重试。
- **多仓库与本地目录**：可配置多个 GitHub / GitLab / Gitee 仓库，左侧统一显示所有仓库的 issue（不再需要逐个切换）；本地仓库路径与「定时拉取该仓库 issue」开关统一在「设置 → 仓库」中配置，每个仓库单独保存。未配置有效路径时，在派发修复、继续修复或发布时会弹窗让你手动输入或调用系统目录选择器选择路径，保存后自动继续操作。
- **修复耗时与日志**：运行中实时显示耗时，结束后保留总耗时并持久化；保留最近输出预览，完整日志写入本地文件。
- **Token 自动获取与续期**：优先使用设置中填写的 Token，其次环境变量；均未配置或 GitHub 请求因 Token 过期 / 失效失败时，自动执行 `gh auth token` 获取新 Token 并重试当前请求（覆盖拉取、定时轮询、发布与关闭 issue，派发任务时缺少 Token 也会自动获取）。
- **软件更新**：启动时自动检查更新，设置「更新」页可手动检查、下载、取消；下载 MSI 并校验 SHA-256，退出应用后静默安装并重启。
- **原生桌面体验**：GPUI 自绘标题栏与窗口按钮、设置弹窗（Token / 仓库 / OMP / 拉取 / 发版 / 更新 / 关于）、内置更新日志、底部状态栏与加载状态。

## 工作流程

1. **拉取 Issue**：在左侧输入仓库并点击「拉取」可添加并刷新所有已配置仓库，统一列表会显示所有仓库的 issue（每行标注仓库来源），选择 issue 查看详情。
2. **交给 omp 修复**：点击右上角「交给 omp 修复」。omp 在本地仓库中创建并切换到分支 `oopshelper/issue-<N>`，完成修复、验证并提交；**不会执行 `git push`，也不会创建 PR**。
3. **查看结果**：实时查看会话记录（工具调用卡片可展开参数与输出、思考过程可折叠、用量行显示 Token / 费用 / 耗时）；可停止，之后点击「继续修复」恢复同一会话。
4. **确认发布**：修复完成后，在任务卡片中点击「发布」或「发布并关闭 Issue」，阅读确认框后才会执行合并、打标签、推送、回复与关闭。
5. **批量操作**：在左侧勾选多个 issue，使用「批量发布」「批量发布并关闭」或「关闭所选 Issue」。

## 环境要求

- **系统**：官方发布产物为 Windows x64（`windows-latest` 构建，仅支持 Windows）。源码中的部分逻辑兼容非 Windows，但未提供其他平台的发布包。
- **omp CLI**：需要支持 `--mode rpc` 的本地 `omp`。可在「设置 → OMP」填写 omp 可执行文件路径（留空时自动检测，查找顺序）：
  1. 环境变量 `OMP_BIN` 指定的可执行文件；
  2. `%LOCALAPPDATA%\Tern\omp\bin\omp.exe`（存在时）；
  3. `PATH` 中的 `omp`。
  设置中填写的路径优先于以上自动检测结果；「设置 → OMP」会显示当前生效路径。
- **Git**：发布流程需要 `PATH` 中的 `git`；本地仓库需已配置 `origin` 远端。
- **从源码构建**：Rust stable（使用 edition 2024）；仅生成发布清单 / 发布说明时需要 Node.js。

## 安装与运行

### 下载发布包

从 [Releases](https://github.com/object-1ve/OopsHelper/releases) 下载：

- `OopsHelper-<version>-windows-x64.msi`：MSI 安装包，按当前用户安装到 `%LOCALAPPDATA%\Programs\OopsHelper`（无需管理员权限），创建开始菜单与桌面快捷方式；卸载保留 `%APPDATA%\OopsHelper` 中的配置与任务记录；
- `LICENSE`：MIT + NO CLAUDE License (MITNC-1.0)；
- `SHA256SUMS.txt`：发布资产 SHA-256 校验值；
- `latest.json`：应用内更新清单（指向 MSI）。

后续版本可在应用内「设置 → 更新」中检查并安装。

### 从源码构建

```powershell
cargo test
cargo build --release
.\target\release\OopsHelper.exe
```

## 快速开始

### 1. 配置平台 Token

点击标题栏右上角 ⚙ 打开「设置 → Token」，填写 GitHub / GitLab / Gitee Token 后点击「保存」。

- Token 以**明文**保存在 `%APPDATA%\OopsHelper\config.json`；请勿将配置文件提交到版本库或分享给他人。
- 设置中留空时，会回退到对应环境变量：`GITHUB_TOKEN`、`GITLAB_TOKEN`、`GITEE_TOKEN`。设置中填写的 Token 优先于环境变量。
- GitHub Token 未配置或过期 / 失效（API 401、Git 认证失败）时，会自动执行 `gh auth token` 获取新 Token 并重试当前请求，无需手动更新设置。
- 读取公开仓库的 issue 通常不需要 Token，但会受较低的匿名 API 配额限制；发布（推送、回复、关闭 issue）必须配置有对应写权限的 Token。
- Token 至少需要能读取 issue，并在发布时能推送代码、评论和关闭 issue（例如 GitHub classic PAT 的 `repo` 权限，或 fine-grained PAT 的 Issues 与 Contents 读写权限）。

### 2. 添加仓库

在左侧仓库输入框或「设置 → 仓库」中添加仓库。支持以下格式（末尾 `/` 与 `.git` 会被归一化）：

| 平台 | 输入示例 | 规范化后的仓库键 |
| --- | --- | --- |
| GitHub | `owner/repo`、`github:owner/repo`、`https://github.com/owner/repo` | `owner/repo` |
| GitLab | `gitlab:group/repo`、`gitlab.com/group/sub/repo`、`https://gitlab.com/group/sub/repo/-/issues` | `gitlab.com/group/sub/repo` |
| Gitee | `gitee:owner/repo`、`gitee.com/owner/repo`、`https://gitee.com/owner/repo` | `gitee.com/owner/repo` |

输入后点击右侧「拉取」即可添加到统一列表并刷新；左侧列表统一显示所有已配置仓库的 issue（每行标注仓库来源），无需逐个切换。「设置 → 仓库」可添加、移除仓库，并为每个仓库单独填写本地克隆路径。

### 3. 配置本地仓库路径

omp 的修复与发布都在本地 Git 仓库中进行：

- 在「设置 → 仓库」中为每个仓库填写本地克隆路径（例如 `D:\repos\my-repo`）；本地仓库路径不在左侧栏显示。
- 路径必须存在且包含 `.git`；每个仓库的路径分别保存。
- 每个仓库可单独开启 / 关闭「定时拉取该仓库 issue」：关闭后定时拉取与倒计时会跳过该仓库，仓库与已有 issue 仍保留，手动刷新仍会拉取；重新开启后下一轮立即恢复。
- 未配置或路径失效时，在点击「交给 omp 修复」、继续修复或发布时会弹窗提示，可直接输入路径或点击「选择目录…」调用系统目录选择器，保存后自动继续刚才的操作。
- 发布前本地工作区必须干净（无未提交修改），且能确定主分支（优先 `origin/HEAD`，否则 `main` / `master`）。

### 4. 交给 omp 修复

选中 issue 后点击右上角「交给 omp 修复」（若该仓库尚未配置有效本地路径，会先弹窗要求填写或选择目录）：

- OopsHelper 会启动 `omp --mode rpc --auto-approve --no-ui --cwd <本地仓库> --session-id <会话ID>`，同一时间只运行一个任务，其余排队。
- 提示词要求 omp 创建并切换到分支 `oopshelper/issue-<N>`、最小化修复、运行相关测试并提交，不执行 `git push`、不创建 PR。
- 任务输出实时显示，完整日志保存到 `%APPDATA%\OopsHelper\logs\`；发送给 omp 的提示词保存到 `%APPDATA%\OopsHelper\prompts\`。
- 关闭应用时，运行中的任务会先请求 omp 中止并保存为「已暂停」；下次启动可点击「继续修复」，或打开左侧「重启后自动继续已暂停任务」。恢复时复用同一 `--session-id`，不会从头重做。
- 左侧「自动派发 open issue 到 omp」开启后，每次加载或定时拉取 issue 会把所有已配置仓库中尚无任务的 open issue 按编号从小到大自动加入队列，并分别使用各仓库自己的本地克隆路径；每次完成一个修复后、派发下一个队列任务前会重新拉取 open issue，已被关闭的排队 issue 会被移出队列。

### 5. 发布修复

任务状态变为「已修复」后，任务卡片会显示「发布」与「发布并关闭 Issue」：

1. 校验本地仓库、工作区干净且修复分支 `oopshelper/issue-<N>` 存在；
2. 确定主分支，执行 `git fetch origin --tags`，将本地主分支快进到 `origin/<主分支>`（无法快进则报错中止）；
3. 将修复分支合并进主分支（优先 fast-forward，否则创建 merge commit）；
4. 计算发布标签：若已有 `v*` 标签指向合并后的提交则复用；否则取远端最大的 `vX.Y.Z` 并递增 patch（没有标签时使用 `v0.1.0`）；
5. 推送主分支与标签——标签推送会触发目标仓库自己的打包 / 发布 Action（如果仓库配置了对应工作流）；
6. 通过平台 API 在 issue 中回复（包含 commit hash、标签链接与 omp 最终总结；重试时更新已有回复），并按选择关闭 issue（`state_reason: completed`）。

批量发布按仓库分组处理：同一仓库内的修复分支依次合并并只创建一个 `v*` 标签，每个 issue 的回复引用各自的 commit hash 和同一个标签；跨仓库批量发布会分别在各仓库合并、推送与打标签。发布进度会持久化，失败后修复原因再次发布时会复用已创建的标签与回复，避免重复操作。

### 6. 自动发版

在「设置 → 发版」中开启「自动发版」并配置触发条件（至少保留一个）：

- **距上次发版间隔**：默认 3600 秒，可配置 0（关闭时间条件）或 60–2592000 秒；没有该仓库的历史发版记录时视为已到期；
- **待发布 commit 数**：默认 1，可配置 0（关闭数量条件）或 1–1000；每个已修复未发布的 issue 分支计 1 个待发布 commit；
- **自动发版后关闭对应 issue**：可选开关。

任一已配置仓库存在已修复未发布的 issue 且任一条件满足时，会自动执行与批量发布相同的合并、打标签、推送、回复（及关闭）流程；自动发版失败后等待 5 分钟再重试，错误显示在「设置 → 发版」页。上次发版时间按仓库分别持久化到 `config.json`。

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `GITHUB_TOKEN` | GitHub Token（设置中未填写时使用） |
| `GITLAB_TOKEN` | GitLab Token（设置中未填写时使用） |
| `GITEE_TOKEN` | Gitee Token（设置中未填写时使用） |
| `OMP_BIN` | 指定 omp 可执行文件路径，优先级最高 |
| `OOPSHELPER_GITHUB_API` | 覆盖 GitHub API 基址，默认 `https://api.github.com` |
| `OOPSHELPER_GITLAB_API` | 覆盖 GitLab API 基址，默认 `https://gitlab.com/api/v4` |
| `OOPSHELPER_GITEE_API` | 覆盖 Gitee API 基址，默认 `https://gitee.com/api/v5` |
| `OOPSHELPER_UPDATE_URL` | 覆盖更新清单 `latest.json` 地址（镜像或本地测试） |
| `APPDATA` | 配置、任务记录、提示词、日志与更新缓存所在目录的基准路径 |
| `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` | API 请求、图片下载与更新检查使用的代理环境变量（由 `ureq` 读取） |

## 本地数据

所有应用数据位于 `%APPDATA%\OopsHelper\`：

| 路径 | 内容 |
| --- | --- |
| `config.json` | 已配置仓库列表、状态筛选、每个仓库的本地路径、自动派发 / 自动恢复 / 自动发版配置与各仓库上次发版时间、各平台 Token（明文） |
| `runs.json` | 任务记录：状态、omp `session_id`、输出摘要、最终总结、耗时、日志路径、发布进度（合并提交、标签、回复、关闭状态） |
| `prompts\<repo>_issue-<N>.md` | 发送给 omp 的提示词 |
| `logs\<repo>_issue-<N>.log` | omp RPC 完整日志 |
| `update` | 已下载的更新程序与 `apply-error.log` |

其中 `<repo>` 会把字母、数字、`-`、`_` 以外的字符替换为 `_`（例如 `owner/repo` → `owner_repo`）。

## 软件更新

- 启动时自动检查 `https://github.com/object-1ve/OopsHelper/releases/latest/download/latest.json`，发现新版本时在设置按钮上显示提示点；失败时静默。
- 「设置 → 更新」可手动检查、查看更新说明、下载（支持中断）并安装；下载过程校验文件大小与 SHA-256。
- 安装时以 `OopsHelper.exe --apply-update <pid> <target>` 启动临时替换进程：等待旧进程退出、替换可执行文件并重新启动。替换前会先暂停运行中的 omp 会话。
- 替换失败会写入 `update\apply-error.log`，下次启动在「设置 → 更新」中提示。

## 项目结构

```text
src/
  main.rs          入口、窗口初始化、更新替换模式
  app/             应用状态、界面与控制器（mod / persistence / runs / publish / settings / update / shell / sidebar / detail / titlebar / changelog / widgets）
  forge/           平台 API 与共享模型（github / gitlab / gitee / http / images / types）
  omp/             omp RPC 进程管理、帧处理与提示词模板
  publish/         发布流程：Git 操作、合并、标签、推送、回复与关闭
  input/           自绘单行输入框（IME、选择、剪贴板、右键菜单、光标闪烁）
  updater.rs       更新清单解析、下载校验与可执行文件替换
  changelog.rs     内置 CHANGELOG.md 解析
  theme.rs         配色常量
.github/
  workflows/release.yml   v* 标签触发构建、测试、打包与发布
  scripts/                版本同步、发布说明与 latest.json 生成
CHANGELOG.md        版本更新日志（应用内「关于 → 查看更新日志」展示）
```

## 开发与测试

```powershell
cargo test
cargo build --release
```

单元测试覆盖平台仓库解析与 API 交互、图片提取、omp 提示词与 RPC 帧处理、发布 Git / 标签 / 评论逻辑、更新清单与版本比较，以及应用配置迁移和持久化辅助逻辑。

发布流程由 `.github/workflows/release.yml` 驱动：

- 推送 `v*` 标签（如 `v0.1.2`）时：运行 `cargo test --release` → 同步版本号 → 构建 release（复用同一份 release 依赖产物）→ 用 WiX 打包 MSI 安装包 → 生成 `SHA256SUMS.txt` 与 `latest.json` → 创建 GitHub Release；
- 推送 `master` 且改动 `Cargo.toml` / `Cargo.lock` / 工作流文件时：只运行测试与 release 构建，把依赖缓存写入默认分支供后续 tag 运行恢复（GitHub Actions 缓存不跨 tag 共享）；
- `workflow_dispatch` 可手动构建并上传产物，但不会创建 Release；
- 每周日自动运行 `.github/workflows/cache.yml` 刷新默认分支的 Rust 依赖缓存（`CARGO_INCREMENTAL=0`），标签构建可直接命中缓存。

## 常见问题

- **找不到 omp / 启动失败**：确认 `omp` 已安装并支持 RPC 模式，或在「设置 → OMP」填写 omp 可执行文件路径（也可在启动应用前设置 `OMP_BIN`）；「设置 → OMP」会显示当前生效路径。
- **拉取 issue 报 403 / 429 或配额不足**：在设置中配置对应平台 Token。
- **提示本地仓库路径无效**：路径必须存在且是 Git 仓库根目录（包含 `.git`），不要填写子目录或文件路径。
- **发布失败**：常见原因包括本地有未提交修改、主分支与 `origin` 分叉无法快进、修复分支不存在、本地已存在指向其他提交的同名标签、Token 缺少推送或 issue 写权限。解决后重新点击发布即可，已完成的合并 / 标签 / 回复会复用。
- **GitLab 嵌套群组**：支持 `gitlab.com/group/sub/repo` 形式，也支持直接粘贴 GitLab 仓库 URL（会去掉 `/-/issues` 等后缀）。

## 许可证

本项目采用 [MIT + NO CLAUDE License (MITNC-1.0)](https://github.com/the-shop/mitnc)，详见 [LICENSE](LICENSE)。

## 更新日志

见 [CHANGELOG.md](CHANGELOG.md)。
