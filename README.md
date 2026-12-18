# 爻爻 (yaoyao)

事件驱动、协议优先、可插拔的通用 Agent 框架。Rust 单二进制 CLI，面向本地编码与个人自动化任务。

> [!WARNING]
> 爻爻会执行 shell 命令、读写工作区文件，并读取工作区根目录的 `AGENTS.md` 作为运行指令。
> 只应在可信工作区中运行；不要对不可信仓库或不可信用户开放。
> 默认的 `local` 后端不是操作系统级沙箱。处理不可信任务时请使用 `app-container`，并保留审批流程。

项目当前处于 **developer preview**。首个验证闭环是本地编码 Agent：读取仓库文件、修改代码、执行测试，并依据世界状态继续修正。

## 能做什么

- 事件驱动、可恢复、可审计的 Agent 内核
- 可倒推的推理链：每个调用与答复都能用 `why` 沿依据走回触发它的事实与用户原话
- 事件日志、artifact、会话恢复、分叉和 steering
- 计划账本、结构化上下文、历史压缩
- 文件、Git、MCP、subagent 工具
- Windows AppContainer 执行后端
- OpenAI-compatible 模型适配器（远端端点或本地 Ollama 类服务）
- 本地离线 `echo` 模式

## 环境要求

- Windows 10/11
- Rust 1.99
- Visual Studio Build Tools 2022，安装“使用 C++ 的桌面开发”工作负载

当前版本只以 Windows 为主要运行目标。其他平台尚未纳入 CI。

## 目录结构

| 路径 | 职责 |
|---|---|
| `apps/agent/` | CLI 入口、运行时装配与端到端测试 |
| `crates/` | 24 个 workspace lib crate；协议、端口、内核、循环、工具、存储与 Web 分层 |
| `web/` | GUI 源码；`web/dist` 是主动纳入版本库的构建产物 |
| `scripts/` | 启动、测试、覆盖率、发布验证与浏览器自动化脚本 |
| `perf/` | 性能基线数据 |
| `.github/` | CI 配置 |
| `target/`、`.agent-data/`、`.superpowers/`、`node_modules/` | 本地生成物或代理过程状态，均不提交 |

稳定的工程文档位于仓库根目录；阶段计划、实施记录和实验数据不进入主仓库。

## 双击启动

双击仓库根目录的 `启动爻爻.cmd`（或 ASCII 名 `start-yaoyao.cmd`；两者都只调
`scripts\gui\start.ps1`，真正的逻辑在那一个脚本里）：

- 在 `web/src` 或前端入口比 `web/dist` 新时先 `pnpm build`，再把 `web/dist` 编进二进制；
- 自动构建 `target\debug\agent.exe`；
- 使用 `G:\yaoyao-work` 作为工作区（存在时）；
- 数据目录默认不设置，由二进制决定（显式设置时必须是工作区之外的绝对路径）；
- 在 `7441` 起服务；
- 读到带一次性令牌的 URL 后自动打开默认浏览器；
- 控制台保留服务日志，Ctrl+C 停止。

它不做的事：不创建新会话、不写事件、不把令牌写进日志或 localStorage。

想改成本机配置时：

```powershell
Copy-Item scripts\gui\start.local.ps1.example scripts\gui\start.local.ps1
notepad scripts\gui\start.local.ps1
```

`start.local.ps1` 已在 `.gitignore` 里，可以放模型 key，不要提交。示例里给了
DeepSeek / OpenAI-compatible 的四个环境变量。

步数预算默认不设固定上限。`[budget] max_steps` 省略时，主循环会继续到正常完成或其他显式停止条件；需要严格上限时再写正整数：

```toml
[budget]
# max_steps = 20
```

已有配置中的 `max_steps` 行必须删除，才会得到无固定步数上限的行为。`0` 不是“无限”，会被拒绝；`max_tool_calls`、`max_total_tokens`、`wall_clock_timeout` 和停滞检测仍是独立的安全阀。

启动器参数（直接跑 PowerShell 脚本时）：

```powershell
.\scripts\gui\start.ps1 -Port 7442
.\scripts\gui\start.ps1 -NoBrowser
.\scripts\gui\start.ps1 -SkipBuild
.\scripts\gui\start.ps1 -DryRun -NoPause
```

端口被占用时启动器会直接报出占用进程，不会把第二个服务叠上去。

## 手动启动 / 开发

```powershell
cargo build --workspace
powershell -ExecutionPolicy Bypass -File scripts\test.ps1   # fmt + clippy + 全量测试
```

`-ExecutionPolicy Bypass` 是本机必需的：默认策略拦未签名脚本。`scripts\test.ps1` 是跑门的唯一入口：仓库根可能带 Low 完整性标签，测试二进制继承后打不开 `NUL`，普通 `cargo test` 会假失败；脚本在构建后把测试二进制提到 Medium integrity，并把 `TEMP/TMP` 指到 `%TEMP%\yaoyao-test-tmp`。环境报错时先跑 `powershell -ExecutionPolicy Bypass -File scripts\preflight.ps1`，它报告 TEMP / NUL / 完整性 / 工具链四项事实。

默认使用离线回显模型，不需要网络或凭据：

```powershell
cargo run -p agent -- ask "hello"
```

## 个人配置档位

个人模板在 `examples/personal/config.toml`，提供 `safe`、`coding`、
`coding-online`、`research` 和 `autonomous` 五个档位。把配置放到模型不可写的位置，再选择档位：

```powershell
$env:AGENT_USER_CONFIG = "$env:LOCALAPPDATA\yaoyao-agent\personal-config.toml"
$env:AGENT_SANDBOX = 'app-container'
cargo run -p agent -- --profile coding ask "hello"
```

`coding` 每次 `shell.run` 都询问，命令后端必须是 `app-container`，网络保持
`deny`。需要让命令访问包管理器时，显式设置
`AGENT_SANDBOX_NETWORK=internet`；这是 AppContainer 的宽泛出站能力，不是站点白名单。
`coding-online` 另外允许只读的 `web.request`，其可访问源仍由用户配置的
`[network] allow` 限定；它不会被解释成命令的 origin allowlist。`web.request` 只在执行
后端实际提供 `network.request` 时进入工具面：AppContainer 下还需要把
`AGENT_SANDBOX_NETWORK` 设为 `internet`（`setup.ps1 -Mode coding-online` 会这样写），
只选 profile 而网络仍为 `deny` 时工具面不会提供它。不需要联网时继续用 `coding` + `deny`。

### 全权档位（`autonomous`）

`autonomous` 不在任何一步停下来问：`shell = "allow"`、`network = "allow"` 是策略答案，
不是审批，所以运行不会停在一张没人看的卡片上，也不会因为「等审批」而半个任务挂在那里。
它换掉的是审批，不是边界：

- `AGENT_SANDBOX=app-container` 仍然必需——`local` 对这种风险直接拒绝执行，不会以你的身份跑；
- 工作区边界仍拒绝越界写入；
- 未配置侧车时，B9 的独立审查由确定性规则书（`agent-decision` 的 `rules/1`）承担，不是
  模型。它只拒绝一类动作：命中了凭据路径（`id_rsa`、`id_ed25519`、`.aws/credentials`、
  `.netrc`、`.kube/config` 等）。它不是语义审计——越界写入由 AppContainer 的 ACL 收束，
  提示注入的外传由 egress 配置收束，规则书不假装判断这两件事；
- 确认只发生一次，在开工前：`[completion]` 那条命令就是「什么算完成」的声明。跑过命令的
  任务在检查通过且规则书放行时可以判成 `verified_complete`，而不是永远的
  「已交付·未验证」；没有 `[completion]` 的 `coding` 档仍需 operator 用 `agent verify`
  记录检查。

```powershell
powershell -ExecutionPolicy Bypass -File scripts\personal\setup.ps1 -Workspace G:\yaoyao-work -Mode autonomous
```

这个档位会同时打开沙箱的 `internet`（宽泛出站，见下）和 `web.request` 的站点允许源。
全权之后，唯一挡在「模型读到网页上的指令 → 执行命令 → 把文件发出去」之间的就是这两条 egress
配置，不是审查者：`[network] allow` 只列真正需要的源，不需要包管理器出站时把
`AGENT_SANDBOX_NETWORK` 收回 `deny`。规则书不判断工作有没有解决问题，那是 `[completion]` 的事。
默认 `[completion]` 是 `cargo test --workspace`；AppContainer 内要读取工具链与
`%USERPROFILE%\.cargo`，需先用 `agent sandbox setup --readonly` 授权，否则检查以启动失败
结束（如实记为失败，不会算通过）。

### 「已验证完成」的含义

`verified_complete`（界面「已验证完成」）只断言：运行已经结束，并且一条记录在案、覆盖
当前文件版本的验收检查通过了（含 shell 的任务还要求规则书放行）。它不是对任务执行过程的
审计：operator 用 `agent verify` 事后检查了一个**比任务要求更弱**的现场判据时，状态同样
会变成已验证完成，哪怕模型没有走完你要求的步骤。流程本身若是验收要求（例如「改完必须用
shell 再跑一次」），就让记录在案的检查覆盖该流程，或在验收清单里单独判定；**不要把
「已验证完成」当作「任务要求的每一步都已执行」的证明**。

### 真实模型评测门

在个人配置和真实模型环境变量就绪后运行：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\personal\eval.ps1 -Runs 3
```

脚本只打印通过/失败和报告路径，不打印 key；报告写到
`%LOCALAPPDATA%\yaoyao-agent\eval\`。没有完成至少 3 次真实端点评测时，不应把构建称为
personal build ready。

连接 OpenAI-compatible 端点：

```powershell
$env:AGENT_MODEL_PROVIDER = 'openai'
$env:AGENT_MODEL_BASE_URL = 'https://api.deepseek.com'
$env:AGENT_MODEL_NAME = 'deepseek-flash'
$env:AGENT_MODEL_API_KEY = '<your-key>'
```

凭据只通过环境变量传入，不写入仓库、事件日志或模型上下文。

### 便携包

```powershell
powershell -ExecutionPolicy Bypass -File scripts\personal\package.ps1
```

输出在 `scripts\personal\dist\yaoyao-personal\`：`agent.exe`、`启动爻爻.cmd`、
`config.example.toml`、`README.txt`、`backup.ps1`、`diagnose.ps1` 和仅供对照的
`web\dist`。包内没有 API key、事件日志、`.agent-data` 或开发机的
`start.local.ps1`。`README.txt` 给出干净机器上的完整步骤：独立工作区、
`%LOCALAPPDATA%` 下的个人配置、环境变量、提权执行 `agent.exe sandbox setup`、
启动、`agent verify`、重启后审批续跑、备份与诊断；`diagnose.ps1` 在包内使用
同目录的 `agent.exe`，不需要源码仓。`agent.exe sandbox status` 的就绪判据是
`nul_device=granted` 加上每个机器级目录的 `traverse-only: <path> granted`；
缺任何一项都退出 2，doctor 的 `execution_sandbox` 也 Failed 并点名缺的路径。

### 备份与诊断

```powershell
powershell -ExecutionPolicy Bypass -File scripts\personal\backup.ps1
powershell -ExecutionPolicy Bypass -File scripts\personal\diagnose.ps1
```

备份默认写到 `%LOCALAPPDATA%\yaoyao-agent\backups\`，包含逐文件 SHA-256 清单，且不删除
源数据。支持包默认写到 `%LOCALAPPDATA%\yaoyao-agent\diagnostics\`，包含 `doctor.txt`、
`metrics.txt`、最近会话的 redacted export 与 `manifest.json`；所有匹配
`*KEY*` / `*TOKEN*` / `*SECRET*` 的环境变量值在打包前都会被替换。

## 本地 Web GUI

`agent web` 在同一个进程、同一个二进制里起一个只绑 `127.0.0.1` 的页面：

```powershell
cargo run -p agent -- web
# 爻爻 · web  http://127.0.0.1:7431/#t=<one-time-token>
```

- 终端打印的 URL 里带一次性令牌；页面从 `#t=` 读它，之后每个 API 请求走
  `Authorization: Bearer`。令牌不进日志，也不进 `localStorage`。
- 左侧列出 `<data_dir>/*/events.jsonl` 折出的会话；中间是同一条时间线上的提问、
  工具调用、审批与回答；右侧是这一轮的推理链和真实用量。
- 页面通过 SSE 接收 **durable item**（按 id upsert）与 **live 文本**（只是预览）；
  刷新后从日志整块重建，不依赖前端缓存。
- 写操作只有起轮、回答审批、过期续跑、分叉、切模型、插话、中断、归档/删除会话与
  创建/取消定时。它们和 CLI 走同一套命令：`agent-web` 只负责 HTTP，装配在 `apps/agent`
  的 `WebBackend` 里。
- 审批会用红色标出；允许一次 / 本回合 / 本会话 / 拒绝之后，被挂起的回合通过
  `Resume` 继续。审批卡有 24h TTL 倒计时；过期后出现「继续这一轮」，由
  `POST /resume` 让内核把过期记为「没有派发」并续跑。刷新页面不会丢状态。
- 右栏「改动」读的是日志里最近一次 `git.diff` 的**观察结果**，不现场跑 git；
  「推理链」来自 `/why`；「上下文」来自最近一次 `model/request.prepared` 的历史 /
  工具定义 / 本轮层与输入分项。
- 顶部「导出」可下载 Markdown 或 JSON；工具结果里的 `artifact://sha256/<hash>` 可以
  直接在页面打开，服务端读取时会重新校验摘要。图片 artifact 会按 blob 在页内预览，
  其他类型仍按原样打开。
- 侧栏、右侧面板、正文宽度与输入框高度都可拖动，双击复原；深浅色切换在左下角。
  这些只存在 `localStorage`，不属于会话事实。
- 1080px 以下侧栏收成抽屉，用 ☰ 打开，点遮罩或按 Escape 关闭。
- 顶部「分叉」从最近的闭合回合边界建子会话；侧栏会标出子会话的
  `↳ 分叉自 <parent>`。
- 右栏「子代理」显示父会话通过 `subagent.run` 委派出的 child、provider、目标和状态；
  点 child id 打开对应会话。
- 右栏「定时」列出、创建、取消 Inbox 里的定时条目；实际运行仍由 `tick` / `serve`
  驱动，Web 不会自己起轮。

`agent web` 也遵守 `AGENT_WORKSPACE_DIR`、`AGENT_DATA_DIR`、`AGENT_SANDBOX` 与
`AGENT_MODEL_PROVIDER`；没有配置时默认使用离线 `echo` 模型和当前目录。
一个会话同时只应有一个驱动进程：另一个驱动者会被内核租约挡在 append 之外；
Web 端点不会因此写第二份日志，而是把这次拒绝作为运行提示送回页面。

浏览器冒烟脚本会自己起一个临时服务、种出带 `thinking` / `git.diff` / 审批的会话：

```powershell
npm ci --prefix scripts/gui
node scripts/gui/smoke.mjs
```

## 文档

| 文件 | 内容 |
|---|---|
| `PROJECT.md` | 项目目标、稳定架构、crate 地图、技术栈与运行方式 |
| `CONTRACT.md` | 不变量、判据、退出码、并发、命名与裁决记录 |
| `STYLE.md` | Rust 风格、测试、文档与提交规则 |
| `SECURITY.md` | 安全边界与漏洞报告方式 |

阶段计划、真实使用证据和版本演进记录在独立项目工作区，不进入本仓库。

## 个人模式验收边界

- 个人模式仅支持 Windows 10/11，面向一台受信任机器上的一个本地用户。
- `coding` / `coding-online` / `autonomous` 的 `shell.run` 必须运行在 `app-container`；
  `local` 永不执行高风险命令，也不会被当作 AppContainer 失败后的回退。
- `internet` 是显式、宽泛的 AppContainer `internetClient` opt-in，默认 `deny`；它不是站点
  allowlist。
- `coding-online` 与 `autonomous` 的只读 `web.request` 受用户配置的站点 allowlist 约束；
  宽泛的 `internetClient` 不受站点列表约束。`coding-online` 要调用 `web.request` 时同样需要
  `AGENT_SANDBOX_NETWORK=internet`，`setup.ps1` 会按档位写入。
- 真实 OpenAI-compatible 端点的 3 次 `kernel_eval` 必须产生并保存报告，且全部任务通过，
  才可称为 personal build ready。最近一次报告、干净机器安装与连续真实使用证据在项目
  工作区；在这些验收完成前，不标记 `personal V1 ready`。
- 公网监听、账号、租户、配额、计费和多租户隔离不在个人模式范围内。

## 验证状态

2026-12-18 在 `main` / `72e91d4` 上重跑了本机离线门与 5 个 personal 自测：
`scripts\test.ps1` 通过（fmt、clippy、全量测试 **2502 passed / 0 failed / 19 ignored**），
自测 **5/5 PASS**。原始日志与基线报告在项目工作区
`03_EVIDENCE/2026-12-18_整理与基线复验/`。

这一轮没有重跑 GUI smoke、真实模型端点评测、便携包冒烟和 AppContainer live；这些检查
此前的记录绑定更早的提交，不能直接代表当前 HEAD。当前收口计划与逐项证据以项目工作区
的 `00_INDEX.md` 为准。

## 安全边界

- 不要将 `shell.run` 暴露给不可信用户。
- 不要把 `AGENTS.md` 当作可审计的安全策略；它是模型指令来源，可能包含提示注入。
- `local` 后端受工作区路径约束，但不是 OS 隔离。
- `app-container` 更适合不可信代码，但仍需审批、最小权限和独立工作区。
- 本项目不面向多租户或公网服务部署。

安全问题请按 `SECURITY.md` 私下报告，不要先开公开 issue。

## 许可证

MIT。维护者：道权。
