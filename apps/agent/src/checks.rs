//! The doctor's checks: what this build can say about the state it keeps.
//!
//! Each check answers one question about the durable state under the data
//! directory, one message per session, so a failure names the session and the
//! class rather than only the build. The classes are the corruption shapes the
//! store can actually produce (YA-45): a torn tail, a sequence gap, an entity
//! left open by a crash, a checkpoint whose state the log does not support, and
//! a configuration the profile cannot be resolved from. `build_schema_version`
//! is the sixth and `execution_sandbox` the seventh; both judge the build
//! rather than a log, and the last one reports what the selected backend
//! actually bounds.
//!
//! Two rules shape every session check. First, the session is **leased with a
//! zero wait** before it is read: a log another process is writing must not be
//! judged as torn, and opening it (which is what repairs a torn tail) must not
//! truncate a line that is in flight. A session whose lease cannot be taken is
//! `Skipped`, not `Failed` — there was no evidence, not bad evidence. Second,
//! the checks are read-only apart from that repair: the doctor reports what it
//! finds and never rewrites a log or drops a checkpoint, because a diagnostic
//! that repairs what it inspects cannot be run twice to the same answer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_cli::args::Args;
use agent_kernel::lifecycle;
use agent_ports::doctor::DoctorCheck;
use agent_ports::event_store::{EventStore, EventStoreError};
use agent_ports::execution_environment::SandboxMode;
use agent_projection::{CheckpointVerdict, ModelContextProjection, Projection, SessionProjection};
use agent_protocol::diagnostics::{DiagnosticMessage, HealthCheckId, HealthStatus};
use agent_protocol::ids::{EventSeq, SchemaVersion, SessionId};
use agent_store_jsonl::JsonlEventStore;
use agent_tools_fs::{
    MAX_FILE_BYTES, MAX_OUTPUT_BYTES, SHELL_TIMEOUT_MS, app_container_shell,
    app_container_shell_supports_and_and,
};
use agent_tools_git::GIT_TIMEOUT_MS;

use crate::{config, sandbox};

/// A doctor check that reports the binary's protocol/build schema version.
pub struct BuildHealthCheck {
    schema_version: SchemaVersion,
}

impl BuildHealthCheck {
    pub fn new(schema_version: SchemaVersion) -> Self {
        Self { schema_version }
    }
}

#[async_trait::async_trait]
impl DoctorCheck for BuildHealthCheck {
    fn id(&self) -> HealthCheckId {
        HealthCheckId::new("build_schema_version")
    }

    async fn run(&self) -> Vec<DiagnosticMessage> {
        vec![DiagnosticMessage {
            check_id: self.id(),
            status: HealthStatus::Passed,
            message: format!("schema_version={}", self.schema_version),
        }]
    }
}

/// The session ids under `data_dir`: every directory that holds an
/// `events.jsonl`.
///
/// The store's own layout is the index — there is no registry that could drift
/// from it — and a directory without a log is not a session, because the store
/// creates the log the first time it opens one.
fn session_ids(data_dir: &Path) -> std::io::Result<Vec<SessionId>> {
    let entries = match std::fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if !path.is_dir() || !path.join("events.jsonl").is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            ids.push(SessionId::from_string(name));
        }
    }
    ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    Ok(ids)
}

/// Bytes of the log ending at the last complete line.
///
/// A trailing fragment without a newline is not a record: the store treats it
/// as a torn tail and drops it, so the sequence check must not read it either.
fn complete_len(bytes: &[u8]) -> usize {
    match bytes.iter().rposition(|&b| b == b'\n') {
        Some(last_newline) => last_newline + 1,
        None => 0,
    }
}

/// One check over every session under the data directory.
pub struct SessionHealthCheck {
    id: HealthCheckId,
    store: Arc<JsonlEventStore>,
    data_dir: PathBuf,
    kind: Kind,
}

#[derive(Clone, Copy)]
enum Kind {
    LogTail,
    SeqContiguity,
    OpenEntities,
    CheckpointConsistency,
}

impl SessionHealthCheck {
    /// Whether the log carried a torn trailing fragment.
    ///
    /// The store repairs a torn tail when it opens the log, so this must be the
    /// first check to open a session: it reports the repair the open performed.
    /// A repair another process already made is invisible — a dropped fragment
    /// leaves nothing to read back — and that limit is the store's to state.
    pub fn log_tail(store: Arc<JsonlEventStore>, data_dir: impl Into<PathBuf>) -> Self {
        Self::new("log_tail", store, data_dir.into(), Kind::LogTail)
    }

    /// Whether the durable sequence numbers are 0, 1, 2, … with no gap.
    pub fn seq_contiguity(store: Arc<JsonlEventStore>, data_dir: impl Into<PathBuf>) -> Self {
        Self::new("seq_contiguity", store, data_dir.into(), Kind::SeqContiguity)
    }

    /// Whether any run, turn, or step is open with no terminal event.
    pub fn open_entities(store: Arc<JsonlEventStore>, data_dir: impl Into<PathBuf>) -> Self {
        Self::new("open_entities", store, data_dir.into(), Kind::OpenEntities)
    }

    /// Whether each projection checkpoint's state is what folding the log up to
    /// its own sequence produces.
    pub fn checkpoint_consistency(
        store: Arc<JsonlEventStore>,
        data_dir: impl Into<PathBuf>,
    ) -> Self {
        Self::new("checkpoint_consistency", store, data_dir.into(), Kind::CheckpointConsistency)
    }

    fn new(id: &str, store: Arc<JsonlEventStore>, data_dir: PathBuf, kind: Kind) -> Self {
        Self { id: HealthCheckId::new(id), store, data_dir, kind }
    }

    fn message(
        &self,
        status: HealthStatus,
        session: &SessionId,
        detail: String,
    ) -> DiagnosticMessage {
        DiagnosticMessage {
            check_id: self.id.clone(),
            status,
            message: format!("session '{}': {detail}", session.as_str()),
        }
    }

    async fn judge(&self, session: &SessionId) -> DiagnosticMessage {
        // Zero-wait lease: a live writer is "not judged", never "judged torn".
        // The guard lives to the end of this method, so the read below cannot
        // race an append.
        let _lease = match self.store.lease(session).await {
            Ok(lease) => lease,
            Err(EventStoreError::ConcurrentWriter(_)) => {
                return self.message(
                    HealthStatus::Skipped,
                    session,
                    "skipped, another process holds the session lease".to_string(),
                );
            }
            Err(e) => {
                return self.message(
                    HealthStatus::Failed,
                    session,
                    format!("cannot take the session lease: {e}"),
                );
            }
        };

        match self.kind {
            Kind::LogTail => self.judge_tail(session),
            Kind::SeqContiguity => self.judge_seq(session),
            Kind::OpenEntities => self.judge_entities(session).await,
            Kind::CheckpointConsistency => self.judge_checkpoints(session).await,
        }
    }

    fn judge_tail(&self, session: &SessionId) -> DiagnosticMessage {
        match self.store.repaired_tail(session) {
            Ok(None) => self.message(HealthStatus::Passed, session, "tail intact".to_string()),
            Ok(Some(bytes)) => self.message(
                HealthStatus::Failed,
                session,
                format!(
                    "the log ended in a torn fragment; {bytes} bytes were dropped and the \
                     file truncated (a write was interrupted)"
                ),
            ),
            Err(e) => {
                self.message(HealthStatus::Failed, session, format!("cannot open the log: {e}"))
            }
        }
    }

    fn judge_seq(&self, session: &SessionId) -> DiagnosticMessage {
        let path = self.data_dir.join(session.as_str()).join("events.jsonl");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                return self.message(
                    HealthStatus::Failed,
                    session,
                    format!("cannot read the log: {e}"),
                );
            }
        };

        let mut expected = 0u64;
        for (index, line) in bytes[..complete_len(&bytes)]
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .enumerate()
        {
            let seq = serde_json::from_slice::<serde_json::Value>(line)
                .ok()
                .and_then(|event| event.get("seq").and_then(|seq| seq.as_u64()));
            match seq {
                Some(seq) if seq == expected => expected += 1,
                Some(seq) => {
                    return self.message(
                        HealthStatus::Failed,
                        session,
                        format!(
                            "seq gap: line {} carries seq {seq}, expected {expected}",
                            index + 1
                        ),
                    );
                }
                None => {
                    return self.message(
                        HealthStatus::Failed,
                        session,
                        format!("line {} is not a readable event", index + 1),
                    );
                }
            }
        }

        let detail = match expected {
            0 => "no events recorded".to_string(),
            count => format!("{count} events, seq 0..{} contiguous", count - 1),
        };
        self.message(HealthStatus::Passed, session, detail)
    }

    async fn judge_entities(&self, session: &SessionId) -> DiagnosticMessage {
        let events = match self.store.read_stream(session, EventSeq::ZERO, usize::MAX).await {
            Ok(events) => events,
            Err(e) => {
                return self.message(
                    HealthStatus::Failed,
                    session,
                    format!("cannot read the log: {e}"),
                );
            }
        };
        let state = lifecycle::fold(&events);

        // A yielded turn is paused on purpose: recovery leaves its step, turn,
        // and run open for `resume` to carry forward, so reporting them here
        // would call a session waiting for a person a crash.
        if let Some(turn) = state.yielded_turn {
            return self.message(
                HealthStatus::Skipped,
                session,
                format!("paused at turn {}, waiting for a decision", turn.as_str()),
            );
        }

        let mut open = Vec::new();
        if let Some(step) = state.open_step {
            open.push(format!("step {}", step.as_str()));
        }
        if let Some(turn) = state.open_turn {
            open.push(format!("turn {}", turn.as_str()));
        }
        if let Some(run) = state.open_run {
            open.push(format!("run {}", run.as_str()));
        }
        if open.is_empty() {
            self.message(HealthStatus::Passed, session, "no entity left open".to_string())
        } else {
            self.message(
                HealthStatus::Failed,
                session,
                format!(
                    "open with no terminal event: {} (a crash, or recovery never ran)",
                    open.join(", ")
                ),
            )
        }
    }

    async fn judge_checkpoints(&self, session: &SessionId) -> DiagnosticMessage {
        let store: Arc<dyn EventStore> = self.store.clone();
        let session_projection =
            Projection::new(SessionProjection::new(), store.clone(), self.data_dir.clone());
        let context_projection =
            Projection::new(ModelContextProjection::new(), store, self.data_dir.clone());

        let verdicts = [
            ("session", session_projection.check_checkpoint(session).await),
            ("model-context", context_projection.check_checkpoint(session).await),
        ];

        let mut failures = Vec::new();
        let mut details = Vec::new();
        for (key, verdict) in verdicts {
            match verdict {
                Ok(CheckpointVerdict::Diverges { as_of_seq }) => failures.push(format!(
                    "{key} checkpoint diverges at seq {}: the log does not support its state",
                    described_seq(as_of_seq)
                )),
                Ok(verdict) => details.push(format!("{key}: {}", describe_verdict(&verdict))),
                Err(e) => failures.push(format!("cannot compare the {key} checkpoint: {e}")),
            }
        }

        if failures.is_empty() {
            self.message(
                HealthStatus::Passed,
                session,
                format!("checkpoints agree ({})", details.join(", ")),
            )
        } else {
            self.message(HealthStatus::Failed, session, failures.join("; "))
        }
    }
}

#[async_trait::async_trait]
impl DoctorCheck for SessionHealthCheck {
    fn id(&self) -> HealthCheckId {
        self.id.clone()
    }

    async fn run(&self) -> Vec<DiagnosticMessage> {
        let sessions = match session_ids(&self.data_dir) {
            Ok(sessions) => sessions,
            Err(e) => {
                return vec![DiagnosticMessage {
                    check_id: self.id.clone(),
                    status: HealthStatus::Failed,
                    message: format!("cannot list sessions under {}: {e}", self.data_dir.display()),
                }];
            }
        };
        if sessions.is_empty() {
            return vec![DiagnosticMessage {
                check_id: self.id.clone(),
                status: HealthStatus::Skipped,
                message: format!("no sessions under {}", self.data_dir.display()),
            }];
        }

        let mut messages = Vec::with_capacity(sessions.len());
        for session in &sessions {
            messages.push(self.judge(session).await);
        }
        messages
    }
}

fn describe_verdict(verdict: &CheckpointVerdict) -> String {
    match verdict {
        CheckpointVerdict::Absent => "absent".to_string(),
        CheckpointVerdict::Unusable => "unusable, ignored".to_string(),
        CheckpointVerdict::Ungrounded { claimed } => {
            format!("ungrounded at seq {}, ignored", claimed.as_u64())
        }
        CheckpointVerdict::Matches { as_of_seq } => {
            format!("matches at seq {}", described_seq(*as_of_seq))
        }
        CheckpointVerdict::Diverges { as_of_seq } => {
            format!("diverges at seq {}", described_seq(*as_of_seq))
        }
    }
}

fn described_seq(seq: Option<EventSeq>) -> String {
    match seq {
        Some(seq) => seq.as_u64().to_string(),
        None => "start".to_string(),
    }
}

/// How the doctor describes `web.request`'s egress for the selected backend.
///
/// "The allowlist names a site" and "this run offers the tool" are two facts.
/// AppContainer with `network = deny` advertises no `network.request`, so the
/// gateway drops `web.request` even when `[network] allow` is populated. The
/// doctor says which of the two is true instead of promising a tool the run
/// will not offer.
fn web_request_egress(mode: SandboxMode, network_allowed: bool, origins: &[String]) -> String {
    let offered = match mode {
        SandboxMode::ReadOnly => false,
        SandboxMode::WorkspaceSandbox => network_allowed,
        // The local backend runs commands as the user and has host network;
        // `container` is not shipped in this build and is refused elsewhere.
        SandboxMode::LocalProcess | SandboxMode::Container => true,
    };
    if !offered {
        let why = match mode {
            SandboxMode::ReadOnly => "execution backend is read-only".to_string(),
            SandboxMode::WorkspaceSandbox => {
                "app-container network is deny; set AGENT_SANDBOX_NETWORK=internet".to_string()
            }
            _ => "execution backend does not advertise network.request".to_string(),
        };
        return if origins.is_empty() {
            format!("web.request is not offered in this run ({why})")
        } else {
            format!(
                "web.request is not offered in this run ({why}); configured allowlist: {}",
                origins.join(", ")
            )
        };
    }
    if origins.is_empty() {
        "web.request reaches no site (no [network] allow)".to_string()
    } else {
        format!("web.request may reach {}", origins.join(", "))
    }
}

/// A doctor check that reports whether the configuration resolves.
pub struct ProfileHealthCheck {
    workspace_root: String,
    args: Args,
}

impl ProfileHealthCheck {
    /// The doctor judges the same configuration every command assembles under.
    pub fn new(workspace_root: impl Into<String>, args: Args) -> Self {
        Self { workspace_root: workspace_root.into(), args }
    }
}

#[async_trait::async_trait]
impl DoctorCheck for ProfileHealthCheck {
    fn id(&self) -> HealthCheckId {
        HealthCheckId::new("profile_resolution")
    }

    async fn run(&self) -> Vec<DiagnosticMessage> {
        let (status, message) = match config::load(&self.workspace_root, &self.args) {
            // The egress the run would have, said beside the profile it
            // resolved: "the tool is offered" and "the tool can reach a site"
            // are different facts, and the second is the one a person is
            // asking when a fetch is refused. Validated here on the same terms
            // the assembly validates it, so the doctor cannot pass a
            // configuration the run would refuse to start under.
            Ok(resolved) => {
                match agent_tools_web::NetworkAllowlist::from_origins(&resolved.network_allow) {
                    Ok(allowlist) => {
                        let origins = allowlist.origins();
                        // The allowlist is what the tool *may* reach, not proof
                        // that the tool is on this run's surface: an AppContainer
                        // with `network = deny` drops `network.request` from the
                        // advertised set, and the gateway then removes
                        // `web.request`. Saying "may reach" there is the exact
                        // confusion V4's T05 hit; report what the selected
                        // backend will actually advertise.
                        let egress = match (
                            sandbox::from_environment(),
                            sandbox::network_from_environment(),
                        ) {
                            (Ok(mode), Ok(network)) => web_request_egress(mode, network, &origins),
                            _ => format!(
                                "web.request availability is unknown: the execution backend or \
                                 network policy is invalid (see execution_sandbox); {}",
                                if origins.is_empty() {
                                    "no [network] allow configured".to_string()
                                } else {
                                    format!("configured allowlist: {}", origins.join(", "))
                                }
                            ),
                        };
                        // The same intersection the assembly performs, so this
                        // line cannot promise a name the gateway would refuse
                        // (CONTRACT §7 #181).
                        let secrets = crate::stack::effective_tool_secrets(
                            std::env::var("AGENT_TOOL_SECRETS").ok().as_deref(),
                            resolved.secret_allow.as_deref(),
                        );
                        let names: Vec<String> =
                            secrets.iter().map(|secret| secret.name.clone()).collect();
                        let resolve = if names.is_empty() {
                            "no secret reference resolves".to_string()
                        } else {
                            format!("secret references resolve {}", names.join(", "))
                        };
                        (
                            HealthStatus::Passed,
                            format!(
                                "profile '{}' resolves; {egress}; {resolve}",
                                resolved.profile_id
                            ),
                        )
                    }
                    Err(e) => (
                        HealthStatus::Failed,
                        format!("the network allowlist does not resolve: {e}"),
                    ),
                }
            }
            Err(e) => (HealthStatus::Failed, format!("the configuration does not resolve: {e}")),
        };
        vec![DiagnosticMessage { check_id: self.id(), status, message }]
    }
}

/// A doctor check that reports the execution backend the host selected.
///
/// The mode is a host decision (`AGENT_SANDBOX`), so the doctor reads it the
/// same way a run does and says what it means for this build: the numbers come
/// from the constants the environment applies, and the message names what the
/// mode does **not** isolate. A run that selected a backend this build does not
/// have is a failure — the run would refuse to start, and a doctor that passed
/// it would be describing a machine that cannot run.
pub struct ExecutionSandboxCheck {
    selection: Result<SandboxMode, sandbox::SandboxError>,
    network: Result<bool, sandbox::SandboxError>,
}

impl ExecutionSandboxCheck {
    /// The backend and network policy the host environment selects.
    pub fn from_environment() -> Self {
        Self {
            selection: sandbox::from_environment(),
            network: sandbox::network_from_environment(),
        }
    }
}

#[async_trait::async_trait]
impl DoctorCheck for ExecutionSandboxCheck {
    fn id(&self) -> HealthCheckId {
        HealthCheckId::new("execution_sandbox")
    }

    async fn run(&self) -> Vec<DiagnosticMessage> {
        // The network policy is read for every mode, not only the sandboxed
        // ones: a value this build cannot honour would otherwise go unreported
        // by a doctor that passed, and refuse the next command someone ran.
        if let Err(error) = &self.network {
            return vec![DiagnosticMessage {
                check_id: self.id(),
                status: HealthStatus::Failed,
                message: error.to_string(),
            }];
        }
        if matches!(&self.network, Ok(true))
            && let Ok(mode) = &self.selection
            && *mode != SandboxMode::WorkspaceSandbox
        {
            return vec![DiagnosticMessage {
                check_id: self.id(),
                status: HealthStatus::Failed,
                message: format!(
                    "AGENT_SANDBOX_NETWORK=internet requires AGENT_SANDBOX=app-container; {} cannot bound a command's traffic",
                    sandbox::label(*mode)
                ),
            }];
        }
        let (status, message) = match &self.selection {
            Ok(SandboxMode::ReadOnly) => (
                HealthStatus::Passed,
                format!(
                    "mode=read-only; file reads and memory search only; refused: fs.write \
                     process.spawn network.request; limits: file_cap_bytes={MAX_FILE_BYTES} \
                     (no command, so no shell or git timeout applies)"
                ),
            ),
            // `local` is the trusted-workspace backend, not the high-privilege
            // one: an action that needs a real process or a write at `L2` or
            // above is refused here rather than run as this user
            // (CONTRACT §7 #179). A doctor line that said "confined to the
            // workspace" and stopped there would read as a boundary this
            // backend does not have.
            Ok(SandboxMode::LocalProcess) => (
                HealthStatus::Passed,
                format!(
                    "mode=local; file tools and command cwd are confined to the workspace and \
                     the child environment is allowlisted; refused: any action that starts a \
                     process or writes a path at risk l2 or higher — `shell.run` is l3, so no \
                     command runs on this backend; a command runs as this user, so nothing \
                     bounds what it opens or where it connects. Run high-risk work under \
                     AGENT_SANDBOX=app-container; not isolated: the network is not bounded by \
                     this backend; limits: \
                     shell_timeout_ms={SHELL_TIMEOUT_MS} git_timeout_ms={GIT_TIMEOUT_MS} \
                     output_cap_bytes={MAX_OUTPUT_BYTES} file_cap_bytes={MAX_FILE_BYTES}"
                ),
            ),
            Ok(SandboxMode::WorkspaceSandbox) => {
                // Checked above for every mode; the value is this run's policy.
                let network = sandbox::network_label(matches!(&self.network, Ok(true)));
                // Read-only probe: derive the SID and read the null-device DACL.
                // It creates no profile and spawns nothing, so running the
                // doctor cannot change the machine it is examining.
                match agent_sandbox_win::status(agent_sandbox_win::PROFILE_NAME) {
                    Ok(status) => app_container_status(&status, network),
                    Err(error) => (HealthStatus::Failed, format!("mode=app-container; {error}")),
                }
            }
            Ok(other) => (
                HealthStatus::Failed,
                format!(
                    "mode={}; this build has no backend for it, so runs selecting it will not start",
                    sandbox::label(*other)
                ),
            ),
            Err(error) => (HealthStatus::Failed, error.to_string()),
        };
        vec![DiagnosticMessage { check_id: self.id(), status, message }]
    }
}

/// The doctor's `execution_sandbox` verdict for an AppContainer status probe.
///
/// Split from the environment read so a test can drive the three outcomes —
/// null-device grant missing, machine-wide traverse missing, and ready —
/// without a machine that actually has a missing setup artifact.
fn app_container_status(
    status: &agent_sandbox_win::Status,
    network: &str,
) -> (HealthStatus, String) {
    if !status.nul_granted {
        return (
            HealthStatus::Failed,
            format!(
                "mode=app-container; profile={} sid={} but its setup is not in \
                 place: the null-device grant is missing. Windows resets that \
                 device's security descriptor at every boot, so a machine set up \
                 before needs `agent sandbox setup` run again from an elevated \
                 prompt, then the doctor again",
                status.profile, status.sid
            ),
        );
    }
    if !status.is_ready() {
        let missing = status.missing_traverse();
        return (
            HealthStatus::Failed,
            format!(
                "mode=app-container; profile={} sid={} nul_device=granted but the \
                 AppContainer setup is not in place: the traverse-only grant is \
                 missing for {}. A workspace below C:\\Users or C:\\ProgramData \
                 cannot start a shell there (Set-Location: Access is denied, exit \
                 70). Run `agent sandbox setup` from an elevated prompt and check \
                 that it prints `granted traverse-only: <path>` for each directory",
                status.profile,
                status.sid,
                missing.join(", ")
            ),
        );
    }
    (
        HealthStatus::Passed,
        format!(
            "mode=app-container; commands run in an AppContainer package \
             (profile={} sid={}) with a kill-on-close job object and an \
             allowlisted environment; reads and writes outside the granted \
             roots are refused by the kernel (files Windows itself opens to \
             every AppContainer, some system files, remain readable); \
             high-risk workspace actions (l2 and above) are admitted on this \
             backend and refused on `local` (CONTRACT §7 #179); \
             network={network}; traverse=ready; shell={} ({}); \
             the file tools answer from a helper process inside the container; \
             not isolated: container commands can write anywhere they were \
             granted; limits: \
             shell_timeout_ms={SHELL_TIMEOUT_MS} git_timeout_ms={GIT_TIMEOUT_MS} \
             output_cap_bytes={MAX_OUTPUT_BYTES} file_cap_bytes={MAX_FILE_BYTES}",
            status.profile,
            status.sid,
            app_container_shell(),
            if app_container_shell_supports_and_and() {
                "supports && and ||"
            } else {
                "PowerShell 5.1: no && or ||"
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Vec<String> {
        vec!["https://example.com".to_string()]
    }

    #[test]
    fn a_read_only_run_does_not_promise_web_request() {
        let line = web_request_egress(SandboxMode::ReadOnly, true, &origins());
        assert!(line.contains("web.request is not offered"), "{line}");
        assert!(line.contains("read-only"), "{line}");
        assert!(!line.contains("may reach"), "{line}");
    }

    #[test]
    fn app_container_deny_says_the_tool_is_not_offered_and_how_to_open_it() {
        let line = web_request_egress(SandboxMode::WorkspaceSandbox, false, &origins());
        assert!(line.contains("web.request is not offered"), "{line}");
        assert!(line.contains("AGENT_SANDBOX_NETWORK=internet"), "{line}");
        assert!(line.contains("configured allowlist: https://example.com"), "{line}");
        assert!(!line.contains("may reach"), "{line}");
    }

    #[test]
    fn app_container_with_internet_reports_the_allowlist() {
        let line = web_request_egress(SandboxMode::WorkspaceSandbox, true, &origins());
        assert!(line.contains("web.request may reach https://example.com"), "{line}");
    }

    #[test]
    fn local_reports_the_allowlist_and_an_empty_one_reaches_nothing() {
        let line = web_request_egress(SandboxMode::LocalProcess, false, &origins());
        assert!(line.contains("web.request may reach https://example.com"), "{line}");
        let empty = web_request_egress(SandboxMode::LocalProcess, false, &[]);
        assert!(empty.contains("reaches no site"), "{empty}");
    }

    #[test]
    fn a_denied_app_container_without_an_allowlist_still_says_not_offered() {
        let line = web_request_egress(SandboxMode::WorkspaceSandbox, false, &[]);
        assert!(line.contains("web.request is not offered"), "{line}");
        assert!(!line.contains("reaches no site"), "{line}");
    }

    fn sandbox_status(nul_granted: bool, traverse: &[(&str, bool)]) -> agent_sandbox_win::Status {
        agent_sandbox_win::Status {
            profile: "test".to_string(),
            sid: "S-1-15-2-test".to_string(),
            nul_granted,
            traverse: traverse
                .iter()
                .map(|(path, granted)| agent_sandbox_win::TraverseGrant {
                    path: (*path).to_string(),
                    granted: *granted,
                })
                .collect(),
        }
    }

    #[test]
    fn the_doctor_fails_when_a_traverse_grant_is_missing() {
        let status = sandbox_status(true, &[(r"C:\Users", false), (r"C:\ProgramData", true)]);
        let (health, message) = app_container_status(&status, "deny");
        assert_eq!(health, HealthStatus::Failed);
        assert!(message.contains("traverse-only grant is missing"), "{message}");
        assert!(message.contains(r"C:\Users"), "{message}");
        assert!(message.contains("agent sandbox setup"), "{message}");
        assert!(!message.contains("traverse=ready"), "{message}");
    }

    #[test]
    fn the_doctor_passes_only_when_null_device_and_traverse_are_present() {
        let ready = sandbox_status(true, &[(r"C:\Users", true), (r"C:\ProgramData", true)]);
        let (health, message) = app_container_status(&ready, "deny");
        assert_eq!(health, HealthStatus::Passed);
        assert!(message.contains("traverse=ready"), "{message}");

        let no_nul = sandbox_status(false, &[(r"C:\Users", true)]);
        let (health, message) = app_container_status(&no_nul, "deny");
        assert_eq!(health, HealthStatus::Failed);
        assert!(message.contains("null-device grant is missing"), "{message}");
    }
}
