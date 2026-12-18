# Security Policy

## Supported versions

爻爻目前处于 developer preview。只有最新 `main` 分支接受安全修复。

## Reporting a vulnerability

请通过 GitHub 的私密安全公告报告：

https://github.com/ianxiaolizi/yaoyao/security/advisories/new

不要在公开 issue 中披露未修复的漏洞、凭据或可利用细节。

报告中请尽量包含：

- 受影响版本或提交
- 复现步骤
- 影响范围
- 是否涉及命令执行、路径逃逸、凭据泄漏、沙箱绕过或提示注入

## Security model

爻爻是一个会执行命令和修改文件的 Agent。审批和沙箱用于降低风险，但不构成对恶意多租户环境的完整隔离。

安全使用要求：

- 只在可信工作区运行
- 不要对不可信用户开放 `shell.run`
- 不要把 `AGENTS.md` 视为安全策略
- 不可信代码优先使用 `app-container`
- 为每个任务使用独立工作区和最低必要权限
- 不要把本项目当前版本部署为公网多租户服务

### AppContainer 命令网络

`AGENT_SANDBOX_NETWORK=internet` 显式打开 Windows AppContainer 的
`internetClient` 能力，只对 `AGENT_SANDBOX=app-container` 生效。这是**宽泛出站**，
不是按站点限定的 origin allowlist，也不等价于只读 `web.request` 的允许源列表。
它用于受信任的个人机器，默认仍是 `deny`；旧拼写 `allow` 继续失败关闭。

## Personal mode boundary

Personal mode is Windows-only and assumes one trusted local user on one trusted machine.
`coding` / `coding-online` / `autonomous` require AppContainer for shell execution;
`local` is not a fallback. The `internet` network mode is broad `internetClient` egress
and must remain opt-in. `autonomous` removes approval cards, not the sandbox, workspace
boundary or egress configuration. The loopback Web GUI, one-time bearer token, approval
ledger, backup and diagnostics are personal-use controls, not a multi-tenant security
boundary.
