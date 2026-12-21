# OopsHelper 更新日志

## 0.1.0 · 2026-12-21

### ✨ 新功能

- **开源协议**：采用 MIT + NO CLAUDE License (MITNC-1.0)，详见 [LICENSE](LICENSE)
- **Issue 浏览**：支持从 GitHub / GitLab / Gitee 仓库拉取 issue，支持 `Open` / `Closed` / `All` 筛选、按标题 / 编号 / 作者 / 标签过滤，以及正文、标签与时间详情
- **omp RPC 自动修复**：把 issue 派发给本地 [omp](https://github.com/earendil-works/pi)（`--mode rpc`），实时展示工具调用与回复，支持停止、暂停、继续修复同一会话与重启后自动恢复
- **发布到代码托管平台**：在 GitHub / GitLab / Gitee 仓库中把 `oopshelper/issue-<N>` 分支合并到主分支，创建并推送下一个 `v*` 标签（触发仓库的打包 Action），回复 issue（附带 commit hash 与标签）并可关闭 issue
- **批量发布与批量关闭**：可一次勾选多个已修复 issue 一起发布，整批只创建一个标签；也支持批量关闭所选 issue
- **Issue 图片附件**：自动提取正文中的 `<img src>` 与 Markdown 图片，下载后通过 RPC `prompt` 的 `images` 字段随消息发送给 omp
- **多仓库与本地目录**：可配置并切换多个 GitHub / GitLab / Gitee 仓库，每个仓库单独保存本地克隆路径与任务记录；设置「仓库」页可直接为每个仓库填写本地代码库路径
- **修复耗时统计**：运行中实时显示已运行时长，结束后显示总耗时，并持久化到 `runs.json`
- **设置界面**：在标题栏右上角打开设置，采用左侧导航（Token / 仓库 / 更新 / 关于）+ 主体区域布局；GitHub / GitLab / Gitee Token 保存到本机 `config.json`（并支持 `GITHUB_TOKEN` / `GITLAB_TOKEN` / `GITEE_TOKEN` 环境变量），支持管理仓库列表
- **软件更新**：设置「更新」页检查并安装新版本，展示更新说明与下载进度、支持中断，SHA-256 校验后退出应用静默安装 MSI 并重启；启动时自动检查并在设置按钮显示提示点
-- **GitHub Actions 发版**：推送 `v*` 标签自动用 WiX 构建 Windows MSI 安装包（`*-windows-x64.msi`）、SHA256SUMS.txt 与 `latest.json`，创建 GitHub Release；每周定时刷新默认分支 Rust 依赖缓存

### ⚡ 改进

- **定时自动拉取**：左侧栏开启后每 60 秒增量拉取当前仓库 issue（窗口失焦/后台降为 5 分钟；403/429 与连续失败指数退避；GitHub/GitLab 使用 ETag 条件请求与 `since` / `updated_after`），拉到新 open issue 时可直接触发自动派发
- **状态栏呼吸圆点**：底部状态栏左侧新增黑白渐变的呼吸小圆点，缓慢脉动表示应用运行正常未卡住
- **左侧 Issue 状态提示**：侧边栏 issue 列表显示待发布、发布中、发布失败、已合并主分支、已关闭等状态标签
- **omp 会话渲染**：运行卡片以 Markdown 展示修复总结，会话过程可滚动查看并按工具 / 状态着色，移除 12 行 / 220 字符截断，运行中自动跟随最新输出；工具调用摘要更简洁（edit 显示目标文件，grep 显示匹配模式与路径）
- 原生标题栏与窗口按钮：最小化、最大化 / 还原、关闭与设置入口
- 输入框支持 `Ctrl+V` 与右键菜单粘贴，并带光标闪烁
- 状态栏显示当前平台 API 配额、当前仓库与加载状态
- 修复进度、发布结果与批量选择状态持久化，重启后可恢复

### 🐛 修复

- 修复输入框粘贴无响应的问题
- 修复停止后的任务无法恢复同一 omp 会话的问题
- 修复设置弹窗无法承载多项配置的问题，改为分页导航
- 修复发布回复中的提交与标签链接把中文右括号 `）` 误算进 URL 的问题
