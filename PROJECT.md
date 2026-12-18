# 爻爻 · 项目目标与方向

> 本文件回答「爻爻要成为什么、架构怎么分层、怎么跑起来」。
>
> 这里只放稳定事实：目标、定位、架构、crate 地图、技术栈和运行方式。阶段计划、实施记录、实验数据、版本演进和修复流水放项目工作区，不在本文件累积。改代码之前仍要先读 `CONTRACT.md`（不变量与判据）。

## 一句话

事件驱动、协议优先、可插拔的通用 Agent 框架。Rust 单二进制 CLI。首个验证闭环（本地编码 Agent）已经完成；当前以打磨 Agent 内核为主线，最终目标是成熟的**个人**通用助手，之后扩展到研究、写作、系统操作、个人任务管理。

## 定位：为个人服务

**爻爻为个人服务。** 凡以「多用户 / 产品化 / 可发布 / 给别人跑」为前提的能力，默认不作为目标；确有需要时再逐项评估。

## 首个验证闭环（已达成）

用户在项目目录启动 CLI → Agent 读仓库文件 → 改文件 → 执行命令（测试 / 格式化 / `git status`）→ 据结果继续迭代；
用户在 **step 边界** 可 steering；危险命令需审批；崩溃后可恢复；所有模型请求、工具调用、审批决策、文件副作用**可审计**。

## 当前方向

当前阶段先收口 **个人 V1**：把可重复安装、可验证完成与连续真实使用走完，再继续打磨
**Agent 内核本身**——让它在真实任务中发现问题、根据证据调整，并知道何时停手、如何退出，
而不是继续增加工具数量。

方向原则：

- **结果导向**：任务是否完成由世界状态判定，包括命令、磁盘文件和 `git diff`，不以模型自述为准。
- **失败可行动**：返回给模型的失败信息应简洁说明原因和下一步；完整原文留在事件日志与 artifact 中供复盘。
- **上下文有结构**：用状态、任务、能力、计划和步骤账本组织上下文，按工作集管理预算，避免把历史原样堆进请求。
- **能力尽量沉淀到内核**：重复出现的判断应逐步变成可验证的确定性过程；模型负责理解和处理前沿问题。
- **个人优先**：先在一个有明确裁判的领域做深，再扩展到更广的个人任务。

个人模式的发布边界是 Windows-only、单受信任用户、本地回环 GUI。`coding` /
`coding-online` / `autonomous` 的 shell 必须在 AppContainer 中运行；`internet` 是宽泛且
显式 opt-in 的 `internetClient`，不是 origin allowlist。真实模型 `kernel_eval` 至少 3 次且全部通过前，不得标记 personal build ready。
公开多租户、账号、计费、配额与远程沙箱不在范围内。

个人构建的评测门是真实 OpenAI-compatible 端点上的 `kernel_eval`：至少重复 3 次并保存报告。
没有这份报告，只能称为开发验证通过，不能称为 personal build ready。个人模式仍是
Windows-only，公开多租户服务不在当前范围内。

阶段计划、设计细节、真实使用证据和版本演进记录在项目工作区；稳定的不变量与裁决记录在 `CONTRACT.md` §7。

## 架构与依赖方向（硬规则）

```text
CLI / TUI / IDE / SDK / Web
  → Gateway Commands → Kernel
      Inbox · Scheduler · AgentLoop · PolicyEngine · ApprovalService
      ContextEngine · ModelRouter/ModelProvider · ToolRegistry/ToolProvider
      ExecutionEnvironment · SubagentProvider · EventStore · Projection · ArtifactStore
  ← Durable Events / Live Events / Snapshot
```

```text
apps/agent → cli/gateway/kernel/adapters/context → ports → protocol
protocol → 尽量零依赖    ports → protocol    kernel → ports/protocol/config
```

三条硬规则：

1. **`agent-protocol` 不含业务逻辑；`agent-ports` 不含实现；`agent-kernel` 不依赖具体 OpenAI / SQLite / MCP / shell。**
2. **`loop`（与 `kernel`）不依赖 `projection`**——loop 只认 `agent-ports` 的 `ContextEngine` 端口，实现由 apps 层注入。否则投影引擎会反转依赖方向。
3. **依赖方向由测试把守**，不靠自觉：`crates/agent-testkit/tests/architecture_boundaries.rs` 用集合相等双向钉住**两张**矩阵——运行期 `[dependencies]` 与测试期 `[dev-dependencies]`。清单用 `toml` **解析**而不是逐行扫，所以点表写法、重命名与不含斜杠的成员都看得见；另有一条守卫要求每个 `agent-*` 依赖必须是 workspace 内的 `path`。

workspace 现有 **25 个成员**（24 个 lib crate + `apps/agent` 包；后者同时提供 lib 与 bin）。测试期允许跨层（适配器要对着真调用方测，而不是对着它的假替身），但每一处都必须在矩阵里注明理由，不得悄悄发生。

## crate 地图

| crate | 职责 |
|---|---|
| `agent-protocol` | IDs, Event, DTO, schema 版本（零业务依赖）；请求面是 `InboxItem`；`reason` 是推理链节点与具名规则表 |
| `agent-ports` | EventStore / ModelProvider / ToolProvider / AgentLoop / ToolGateway / ContextEngine 等 trait 缝 |
| `agent-config` | 配置分层与解析 |
| `agent-kernel` | Inbox、Scheduler、Recovery、Policy、Approval、PermissionService（执行前决策账本）、ResourceGuard、Redactor、plugin、fork、resume、subagent、guarded（含秘密引用、快照、安全审查门）、reason 链折叠 |
| `agent-loop` | `DefaultAgentLoop`（model → tool → model → answer） |
| `agent-projection` | 投影引擎 + SessionProjection + ModelContextProjection（纯 fold + checkpoint） |
| `agent-context` | `ProjectionContextEngine`（唯一同时看见 projection 引擎与 loop 面向的端口 `agent-ports` 的 crate；运行期不依赖 `agent-loop`，那是 dev 依赖） |
| `agent-decision` | TableModelRouter / RuleDecisionProvider / DecisionBroker / DeadlineAdvisor（shadow；只实现端口）；`RuleSecurityReviewer`（B9 的确定性审查者：无侧车时按固定规则回答，只拒绝命名了凭据路径的动作） |
| `agent-decision-laya` | Laya 侧车决策适配器（仅 `model_route`，影子模式，失败降级到规则基线） |
| `agent-store-jsonl` | `JsonlEventStore`（每 session 一个 `events.jsonl`） |
| `agent-store-artifact` | `FsArtifactStore`（content-addressed blob） |
| `agent-store-secret` | `EnvSecretProvider`（allowlist 环境变量后端） |
| `agent-tools-fs` | `FsToolProvider`（`fs.list`/`fs.glob`/`fs.grep`/`fs.read`/`fs.write`/`fs.edit`/`shell.run`）+ `LocalExecutionEnvironment`（含 `list_dir`，符号链接只报告不跟随） |
| `agent-tools-git` | git 工具（编码证据链）：`git.status`/`git.diff` 由进程内 libgit2 读取仓库，不 spawn `git`（AppContainer 下 git 拿不到工作目录，`CONTRACT.md` §7 #59） |
| `agent-tools-mcp` | MCP 工具适配器（能力闸门下的注册） |
| `agent-tools-web` | `web.request`：一次只读（`GET`/`HEAD`）HTTP 调用，只去公网地址与用户层 allowlist 里的 origin（每跳重定向重新校验并重新比对 allowlist、DNS 钉住已校验地址）、结果标 `Untrusted`、body 截在 1 MB、per-call 超时上限 120 s（`CONTRACT.md` §7 #144/#180） |
| `agent-subagent-stdio` | 外部 CLI subagent 适配器（stdio 后端） |
| `agent-sandbox-win` | Windows AppContainer 执行后端：profile/SID、ACL 授予、`STARTUPINFOEX` + Job Object 启动；唯一允许 `unsafe` 的 crate（`CONTRACT.md` §7 #38） |
| `agent-model-openai` | OpenAI 兼容适配器（SSE 流式 + ContentBlock 规范化） |
| `agent-index-sqlite` | `SqliteMemoryIndex`（可丢弃的 SQLite 读模型：从日志重建、FTS5 trigram 短语检索 + 短查询子串回退、按相关度排序；版本不符拒绝，只由 `reindex` 重建）+ `memory.search` 工具（装配时绑定当前 session，能力 `memory.read`） |
| `agent-memory-sqlite` | `SqliteMemoryStore`（`<data_dir>/memory.db` 是长期记忆的唯一事实源；版本不符拒绝并提示 `memory export` 手工迁移）+ 模型可见的 `memory.recall` / `memory.remember` / `memory.forget` 工具（`[memory] enabled` 默认关，写走 `memory.write` 能力） |
| `agent-testkit` | FakeEventStore / FakeModel·Tool·Gateway / FakeSecret / FakeDoctorCheck + 架构守卫 |
| `agent-cli` | CLI 命令 runner：`doctor` `run\|ask` `resume` `fork` `steer` `interrupt` `export` `why` `status` `verify` `approve` `deny` `tool` `plugin list\|enable\|disable` `session new\|list\|archive\|unarchive\|delete` `schedule at\|list\|cancel` `tick` `serve` `subagent serve` `web` `memory search\|reindex\|remember\|list\|forget\|export` `context inspect` `metrics [--out]` `artifact get` `rollback` `sandbox setup\|status` |
| `agent-web` | 本地回环 HTTP 入口：内嵌 GUI、一次性令牌、会话/transcript/thinking/why/diff/context/plan/subagent/schedule 读模型、SSE（历史重放 + 实时预览）、导出与 artifact、起轮/审批/过期续跑/分叉/插话/中断；写操作经 `Backend` 缝交给 `apps/agent` 的 `WebBackend`，再由它调用同一套 `agent-cli` 具名命令，不复制内核装配 |
| `apps/agent` | 唯一具体组装入口（二进制）；`instructions` 模块把工作区根部的 `AGENTS.md` + 内置前言组成每次运行的系统指令 |

`agent-kernel` 一个 crate 占 src 的约四分之一；`agent-loop` 的默认循环已拆成 `default.rs`、`default/agent_loop_impl.rs` 与各 recovery/limits 子模块，`agent-cli` 仍较大但受模块大小守卫约束。

## 关键设计决策

| 决策 | 选择 |
|---|---|
| 内核架构 | 事件驱动 + Rust Trait 插拔；崩溃可恢复、可审计、单二进制、可替换 |
| 协议分离 | `agent-protocol` 零业务依赖，CLI、daemon、SDK 与测试共享协议 |
| 权限模型 | fail closed：缺策略或能力时拒绝，不静默降级 |
| Inbox | 内核一等能力，统一承载用户输入、审批、定时唤醒与 steering |
| 模型接入 | provider-neutral 内部协议；第一版提供 OpenAI-compatible 适配器 |
| 前端 | 单页静态资源，Vite + TypeScript 构建、无框架；`web/dist` 作为构建产物提交并嵌入二进制；时间线按回合分块**键控增量更新**（只重画变化的那块）、点击走一次事件委托，活跃回合的流式文本只重绘自身；性能只与本地记录的基线比（`scripts/gui/perf.mjs`），虚拟滚动等有数据再定（`CONTRACT.md` §7 #120） |
| 工具扩展 | 工具名全局唯一；MCP 是工具来源之一，不成为内核协议 |
| 上下文 | 稳定系统前缀 + 状态/任务层 + 计划与步骤账本；按工作集预算压缩 |
| 审计 | 持久化事件是事实源；请求、工具定义、审批和 artifact 均可回读 |
| 执行边界 | 默认 `local`；Windows 可选 `app-container`，选中后失败关闭 |
| 决策中枢 | shadow 模式起步，只记录 trace，不改变主链 |
| 可倒推 | 内核在决策点写 `reason` 节点（situation / reading / stance / action / observation / gate / verdict），每个节点引用具名规则与依据；真实失败或用户纠正会在回合内切位并写 `switch` 节点；`why` 反向展开到事实与用户原话；链不进入模型请求 |
| 项目范围 | 优先服务个人，不按多租户或通用发布平台设计 |

具体裁决、理由和当前约束见 `CONTRACT.md` §7。

## 技术栈

Rust / Cargo，**edition 2024，`rust-version = 1.99`**；tokio 1.53、serde、async-trait、thiserror、chrono、uuid、reqwest 0.12（rustls-tls/stream/json）、futures-util。Windows 专用 FFI 经 `windows-sys`（`[target.'cfg(windows)'.dependencies]`），只在 `agent-sandbox-win` 内使用。

## 怎么跑

```powershell
cargo build --workspace
powershell -ExecutionPolicy Bypass -File scripts\test.ps1   # fmt + clippy + 全量测试
```

`scripts\test.ps1` 是跑门的唯一入口。仓库根可能带 Low 完整性标签，构建出的测试二进制会继承它，导致 CLI 集成测试打不开 `NUL` 而假失败；脚本先 `cargo test --workspace --no-run`，再把 `target\debug` 下的二进制提到 Medium integrity，并把 `TEMP/TMP` 指到 `%TEMP%\yaoyao-test-tmp`。`scripts\preflight.ps1` 在跑门前报告 TEMP / NUL / 完整性 / 工具链。该修复由 `crates/agent-testkit/tests/environment_gate.rs` 把守。

默认 `AGENT_MODEL_PROVIDER=echo`，**离线可跑，不需要网络与凭据**。接真实模型（第一版 OpenAI-compatible）：

| 变量 | 说明 |
|---|---|
| `AGENT_MODEL_PROVIDER` | `echo`（默认）、`local` 或 `openai` |
| `AGENT_MODEL_BASE_URL` | 端点基址，**不含** `/chat/completions`，如 `https://api.deepseek.com` |
| `AGENT_MODEL_NAME` | 模型名，如 `deepseek-flash` |
| `AGENT_MODEL_API_KEY` | 凭据。只以 `SecretRef` 形式进配置，运行时经 `EnvSecretProvider` 解析，**不落盘、不进事件、不进日志** |

> `crates/agent-model-openai/src/config.rs` 里的 `ENV_*` 常量装的是**变量名**，不是值。把 base URL / 模型名 / key 的字面值填进去，等于让 `from_env()` 去找一个以该字面值为名的环境变量：配置直接失败，且 key 明文留在受版本控制的源码里。值只经环境变量传递。

接本地模型（Ollama，或任何 OpenAI 兼容服务）：

| 变量 | 说明 |
|---|---|
| `AGENT_LOCAL_BASE_URL` | 本地端点基址，默认 `http://127.0.0.1:11434/v1`（Ollama 的 OpenAI 兼容端口） |
| `AGENT_LOCAL_MODEL` | 服务端的模型名，如 `qwen3:8b` |
| `AGENT_LOCAL_API_KEY` | 可选。本地服务通常不要；不设时请求不带 `Authorization` 头 |

本地端点是独立的 provider kind（`AGENT_MODEL_PROVIDER=local`，或 web 里按会话选择）。`AGENT_LOCAL_MODEL` 一设，`agent web` 的模型菜单就在远端之外多一项「本地 · <模型名>」；选择写进会话日志，下一轮生效，正在跑的回合不受影响。服务可以先于或晚于 web 进程启动，菜单只按配置列出，不做可达性探测。

`AGENT_TOOL_SECRETS`（逗号分隔的变量名，可选）决定工具参数里可以引用哪些密钥：模型或脚本在参数里写 `secret://env/<NAME>`，网关只在调用真正执行时解析，并把解析值从结果与 provider 错误里按精确串擦掉；事件、审批摘要与导出里只有引用。用引用的调用一律先停下来要一次审批（已有覆盖该能力的授权则直接跑）。没设这个变量时，任何引用都被拒绝（`CONTRACT.md` §7 #121）。

`AGENT_REDACT_HIGH_ENTROPY`（`off` / `warn` / `redact`，默认 `warn`）控制「像密钥但不在已知前缀里」的长 token 怎么处理：`warn` 只把 `high_entropy` 记进工具结果的 redaction 元数据与 `tool/result.high_entropy` 事件，文本原样保留；`redact` 把 token 换成 `***` 并记进 `patterns`；`off` 不扫描。写错的值在装配期拒绝（退 `2`），与 `AGENT_JUDGMENT` 同口径（`CONTRACT.md` §7 #122）。

每次运行开始前，爻爻会读 **workspace root 下的 `AGENTS.md`**（只看根部这一份，不读嵌套文件，也不读 `CLAUDE.md`），与内置前言一起作为本次运行的系统指令。上限 64 KiB；不可读、超限、非 UTF-8 或解析到工作区外，本次运行**不会开始**（退 `2`，inbox 项保持待办）。指令按运行快照记进 `run/started`，所以「模型被告知了什么」与日志是同一条事实；没有这份文件是合法状态，运行照常。

`AGENT_WORKSPACE_DIR` 是 workspace root，**相对路径一律相对它解析，与 cwd 无关**（`ResourceGuard` 与工具层同一基准）。配置里写下的路径也按这条规则：MCP server 与 subagent provider 的 `cwd` 同样相对 workspace root 解析、同样受边界约束，**落在工作区外的不启动该插件/后端**（会在 stderr 记一条 note 并跳过，不会让整次 run 失败）——不写 `cwd` 则维持原样，子进程继承进程的 cwd。`AGENT_DATA_DIR` 放事件日志、artifact 与快照：未设（或空串）时落在平台用户状态根下的 `yaoyao-agent/<workspace-hash>`，与 cwd 无关；显式值必须是**工作区外的绝对路径**，相对路径或落在工作区内都会拒绝启动（退 `2`）。旧 `.agent-data` 不会自动迁移或删除（`CONTRACT.md` §7 #185）。

`AGENT_SANDBOX` 选择执行后端：`read-only`（只读文件 + 记忆检索，拒绝写与命令）、`local`（默认；命令在宿主机上跑，文件与命令 cwd 受 workspace 边界约束）、`app-container`（Windows AppContainer；工作区外写入由内核拒绝）、`docker`（当前 build 尚无后端）。

`app-container` 需要先以管理员权限运行 `sandbox setup`。它的授权、网络策略、启动和保活细节由 `CONTRACT.md` §7 约束；选中但环境未准备好时退 `2`，不会悄悄回落到 `local`。`AGENT_SANDBOX_NETWORK=internet|deny` 控制沙箱网络，默认 `deny`；`internet` 只在 `app-container` 下有效，是宽泛的 `internetClient`，不是站点 allowlist；旧拼写 `allow` 以明确错误拒绝（`CONTRACT.md` §7 #179/#200）。它只对能收回网络的后端生效：`local` 以你的用户身份起命令，网络就是你的网络，`deny` 在那里没有作用（装配时打一行提示，能力层也如实告诉模型「不被该后端限制」）。

模型档位写在 profile 的 `[model]` 里：`main` 是本次运行的模型，`fast` / `thinking` 留给摘要与审查；`--model` 只覆盖 `main`，不会动另两档。今天**只有上下文压缩**按 `summarize` 真的走到 `fast`，`review` 还没有生产者，所以配了 `thinking` 也只会被记录、不会被用到。档位只换模型名，不换 provider——一个进程仍然只说一种 provider kind。没配任何档位时行为与以前完全一致，`profile/resolved` 也不多一个字段（`CONTRACT.md` §7 #118）。配了 `fast` 时，摘要请求用那个模型自己的数字：窗口与补全上限按它声明的派生，推理深度只从它声明过的档位里挑；摘要候选装不下时按整组取最旧的那段，一段都装不下才回落到 `main`；只有 cap、没有完整摘要预算的旧快照同样强制回落到 `main`。显式 reasoning effort 若 fast 模型未声明会在装配期拒绝启动（`CONTRACT.md` §7 #157）。

上下文预算不再写死。路由确定后，爻爻先 `GET /models` 问模型自己声明能装多少，再按预设（`[budget] preset`：`frugal`/`balanced`/`deep`/`max`，默认 `balanced` = 窗口的 1/4）派生这一轮冻结的 `ResolvedContextBudget`：物理窗口、输入工作集、补全上限（**含 reasoning tokens**）、补全上界、压缩预留、压缩触发点、最近保留量。派生是纯整数运算，每个字段的来源（`provider:/models`、`preset:balanced`、`derived:0.25W`、`config`、`fallback`）随 `profile/resolved` 一起落盘，`context inspect` 读的就是这份记录。端点答不出时用保守的 131,072 窗口并标 `fallback`，不再回到 8,000。旧配置里的 `max_input_tokens`/`max_output_tokens` 仍可用；`reserved_output_tokens` 接受但忽略（记一条 note）。模型只产出思路、`finish_reason = length` 时，本次运行会带更大额度（已在物理上限时改降推理深度）重问一次；第二次仍是纯思考才以 `max_output_tokens` 结束，并说明是思考烧完了额度。provider 明确拒绝一条请求太长时（413，或带上下文长度信号的 400），本次运行不重发同一份字节：先结算，再按原子组从最旧删到工作集与触发点取小者以下，把删掉的东西记成一条 `context/compacted`（`strategy = "overflow-trim"`），换新 attempt 只重试一次；再被拒就以 `FatalError` 结束，不会循环。当前用户输入、回合中的用户消息和最新工具周期永远不在删除范围里（`CONTRACT.md` §7 #156、#158）。传输层同理：连接 30 秒、首事件 60 秒、流内空闲 300 秒，没有总时长上限——持续出字的流不会被砍（`CONTRACT.md` §7 #151–#158）。

步数预算与上下文预算分开。`[budget] max_steps` 省略时主循环没有固定步数上限；显式正整数仍在该步数边界停车，`0` 是非法配置。旧 `profile/resolved` 里的数字继续按显式上限读取，缺字段按历史默认 8 读取，新快照的无上限写 JSON `null`。不再因为配置了 Token 或墙钟预算就自动补 300 步；用户取消、停滞检测、工具调用、Token、墙钟、错误和完成判据仍是停止条件。子代理撞到显式步数上限时返回 partial，而不是伪装完成（`CONTRACT.md` §7 #193）。

记忆检索是**词面**的：`entries` 表存事件正文，`entries_fts`（FTS5，`tokenize='trigram'`，external content）负责查找。查询三个字符以上走 trigram 短语匹配，两字（中文常用词，例如「记账」）退回子串扫描——trigram 没有更短的 token，硬走索引会静默零命中。命中按 `score` 排序：`-bm25`（词在事件里有多密、事件有多短）+ 按日志末尾归一的时间项 + 事件种类权重（人说的话 0.3 / 助手的话 0.1 / 工具输出 0），同分取新。`score` 只在一次结果内可比，不是概率；`memory search --json` 会给出它。索引版本 `memory-index/0.2.0`，旧库搜索会得到版本错误，`memory reindex` 重建即可。`CONTRACT.md` §7 #119。

```bash
# 定时唤醒：安排、查看、取消，然后驱动一次
cargo run -p agent -- schedule at +10m "check the repo"
cargo run -p agent -- schedule list
cargo run -p agent -- schedule cancel <item_id>
cargo run -p agent -- tick          # 0 = 跑了一个 turn；2 = 没有可跑的
cargo run -p agent -- serve         # 守护循环：到期就跑；Ctrl-C 退 0；一个 session 一个 serve

# 记忆检索：索引是派生数据，每次搜索前先与日志同步；结果按相关度排序（同分取新）
cargo run -p agent -- memory search xylophone   # 0 = 有结果或没有结果；2 = 搜索没能运行
cargo run -p agent -- memory search 记账 --json # 两字中文走子串回退；JSON 的每个 hit 带 score
cargo run -p agent -- memory reindex            # 丢弃并重建 <data_dir>/<session>/memory.sqlite

# 上下文检查：下一条请求会带什么（大小 / 分类 / 预算 / 最大消息 / 上次请求的实录）
cargo run -p agent -- context inspect            # 空会话也是答案（0）；配置/日志读不了 2
cargo run -p agent -- context inspect --json --top 10   # 一条 JSON；--top 控制最大消息条数

# 指标：turn/工具/审批/压缩/token/耗时的纯日志派生（默认全部会话；--session 收窄）
cargo run -p agent -- metrics                      # 文本；空数据目录也是答案（0）
cargo run -p agent -- metrics --json --out metrics.json   # 派生文档，同一日志重算字节相同

# 倒推一轮的每一步为什么：从答复沿依据走到用户原话（无链时退 2）
cargo run -p agent -- why
cargo run -p agent -- why --turn <turn_id> --json

# 取回日志里出现的 artifact（大工具输出 / MCP 二进制）；locator 或裸 hash 都收
cargo run -p agent -- artifact get artifact://sha256/<hash> --out blob.bin  # 0 = 取到；1 = 没有或已损坏
cargo run -p agent -- artifact get <hash>       # UTF-8 文本直接打到 stdout；二进制必须给 --out

# 工作区与数据目录（PowerShell）
$env:AGENT_WORKSPACE_DIR = 'C:\path\to\workspace'
# 默认不设 AGENT_DATA_DIR：状态落在 %LOCALAPPDATA%\yaoyao-agent\<workspace-hash>。
# 如需显式指定，必须是工作区外的绝对路径：
# $env:AGENT_DATA_DIR = Join-Path $env:LOCALAPPDATA 'yaoyao-agent\my-workspace'

# 联网的适配器测试（默认 #[ignore]，需显式打开）
cargo test -p agent-model-openai --test live_endpoint -- --ignored --nocapture

# AppContainer：宿主准备（需提权；每次开机后重放）与只读状态；真跑用例同样默认 #[ignore]
cargo run -p agent -- sandbox setup --readonly 'C:\path\to\readonly'
cargo run -p agent -- sandbox status
# 登录时自动重放授权（需提权；安装/查看/卸载）
powershell -File scripts/sandbox-boot-task.ps1 -Install
powershell -File scripts/sandbox-boot-task.ps1 -Status
powershell -File scripts/sandbox-boot-task.ps1 -Remove
# AppContainer 真跑用例（release 与 debug）
powershell -File scripts/sandbox-live.ps1
powershell -File scripts/sandbox-live.ps1 -DebugBuild

# 覆盖率门（含 AppContainer 真跑用例）
$env:AGENT_APPCONTAINER_TEST = '1'
powershell -File scripts/coverage.ps1

# M4–M6 离线验收
cargo test -p agent --test m4_acceptance
cargo test -p agent --test m5_acceptance
cargo test -p agent --test m6_acceptance

# 内核评测：真端点、真二进制，任务按结果判定，并记录失败之后的动作
cargo test -p agent --test kernel_eval -- --ignored --nocapture
# 重复次数、只跑指定 fixture、报告路径：KERNEL_EVAL_RUNS=3、KERNEL_EVAL_TASKS=recall,anchor、KERNEL_EVAL_REPORT=<path>
# 思考流水线档位：gates（默认，只保留确定性闸门）/ on（完整 judgment 账本）/ off（评测基线）
$env:AGENT_JUDGMENT = 'on'
```

Windows 注意：Git Bash 的 `/usr/bin/link` 会遮蔽 MSVC 的 `link.exe` 导致链接失败，确保 VS C++ 工具路径在 PATH 中优先；VS Build Tools 2022 需装「使用 C++ 的桌面开发」工作负载。

## 参考来源与采纳

| 参考 | 采纳内容 |
|---|---|
| DeepSeek Harness | Capability Seam, Turn/Step, Session Log, Inbox |
| Codex | ExecPolicy, Sandbox, Protocol crate |
| Hermes | Message UID, Observer/Middleware 分离, FastDecision |
| Claude Code | Capability 声明与同意, Skills 渐进披露 |
| OpenCode | Tool Manifest 快照, Plugin Hook 覆盖点 |
| Dify | Runtime Lease, Deferred Tool, Workflow（暂缓） |

调研材料、选型比较和未采纳方案在项目工作区；本表只记录已采纳的架构参考。

## 文档面

| 文档 | 回答什么 | 谁该读 |
|---|---|---|
| `README.md` | 快速启动、开发命令、Web GUI 入口与安全提示 | 第一次运行或开发 |
| `PROJECT.md`（本文件） | 要成为什么 / 架构与依赖 / 怎么跑 | 所有人，第一次进项目 |
| `CONTRACT.md` | **不变量与判据**：事实源、fail closed、退出码、租约、命名、版本化；术语与分类口径 | **改任何一行代码之前** |
| `STYLE.md` | 代码风格与工程规则：`deny(unsafe_code)`、unwrap 禁令、错误类型、测试与提交约定 | 写代码时 |
| `SECURITY.md` | 信任边界、安全模型与漏洞报告方式 | 涉及执行、权限或发布时 |

阶段计划、实施记录、真实使用证据和版本演进不进入本仓文档，统一放在项目工作区。
