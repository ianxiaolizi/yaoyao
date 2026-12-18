//! The stack a run executes on, assembled in one place.
//!
//! This used to be the body of `main.rs`'s `assemble`, where nothing outside the
//! binary could reach it. The three acceptance suites (`m4`, `m5`, `m6`) each
//! assembled their own copy of the wiring and described it as "the way
//! `apps/agent` assembles one" — a claim no test could check, so the product's
//! assembly could change and every acceptance criterion would still pass. A copy
//! of an assembly is not an assembly. This is the real one, and the tests call
//! it.
//!
//! Two things are injected rather than decided here, and each is one the process
//! environment would otherwise answer:
//!
//! - the **model** ([`SelectedProvider`]), because a test's endpoint is a
//!   scripted transport, not a URL in the environment;
//! - the **advisor** ([`Decisions`]), because the claim "a shadow decision
//!   touches nothing the model sees" is only meaningful next to the run that has
//!   no shadow at all.
//!
//! Everything else is built here and only here: the store, the filesystem
//! boundary, the policy, the tool surface and the plugin registry on it, the
//! guarded gateway, the context engine, the live bus, the scheduler, recovery,
//! resume and fork.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_config::{BudgetPolicy, McpTransport, ResolvedProfile, resolve_context_budget};
use agent_context::ProjectionContextEngine;
use agent_index_sqlite::{MemoryToolProvider, SqliteMemoryIndex};
use agent_kernel::approval::ApprovalService;
use agent_kernel::fork::Fork;
use agent_kernel::guarded::GuardedToolProvider;
use agent_kernel::live_bus::InMemoryLiveEventBus;
use agent_kernel::permission::PermissionService;
use agent_kernel::plugin::{PluginRegistry, RegistryToolProvider};
use agent_kernel::recovery::Recovery;
use agent_kernel::resource_guard::ResourceGuard;
use agent_kernel::resume::Resume;
use agent_kernel::scheduler::{Scheduler, SchedulerError};
use agent_kernel::tools::CompositeToolProvider;
use agent_loop::DefaultAgentLoop;
use agent_memory_sqlite::{MemoryFactsToolProvider, SqliteMemoryStore};
use agent_ports::agent_loop::{AgentLoop, TurnCapabilityFacts};
use agent_ports::artifact_store::ArtifactStore;
use agent_ports::control::ControlHandler;
use agent_ports::decision::DecisionAdvisor;
use agent_ports::execution_environment::{ExecutionEnvironment, SandboxMode};
use agent_ports::intent_adjudication::IntentAdjudicator;
use agent_ports::memory_index::MemoryIndex;
use agent_ports::memory_store::MemoryStore;
use agent_ports::model_provider::{ModelProvider, ResolvedModelCapabilities};
use agent_ports::model_router::ModelRouter;
use agent_ports::permission_classifier::PermissionClassifier;
use agent_ports::process_launcher::ProcessLauncher;
use agent_ports::security_reviewer::SecurityReviewer;
use agent_ports::tool_gateway::ToolGateway;
use agent_ports::tool_provider::ToolProvider;
use agent_ports::verifier::CommandVerifier;
use agent_ports::workspace_snapshot::WorkspaceSnapshotter;
use agent_protocol::ids::SessionId;
use agent_protocol::model::{
    ModelCapabilities, ModelCapabilitySource, ModelRoute, ModelTier, ReasoningEffort,
};
use agent_protocol::permissions::{Capability, PolicyDecision, SecretRef, Workspace};
use agent_protocol::profile::{ResolvedProfileSnapshot, SummaryRouteBudget};
use agent_protocol::redactor::{HighEntropy, Redactor};
use agent_store_artifact::FsArtifactStore;
use agent_store_jsonl::JsonlEventStore;
use agent_store_secret::EnvSecretProvider;
use agent_tools_fs::{
    EnvCommandVerifier, FsToolProvider, FsWorkspaceSnapshotter, LocalExecutionEnvironment,
    SandboxedFileEnvironment,
};
use agent_tools_git::GitToolProvider;
use agent_tools_web::{NetworkAllowlist, WebToolProvider};

use crate::config;
use crate::decisions;
use crate::instructions::WorkspaceInstructions;
use crate::plugins;
use crate::providers::{self, ProviderConfigError, SelectedProvider};
use crate::sandbox;
use crate::subagents;

/// What assembly hands the run: the router it executes with, the advisor that
/// observes (or `None` when the run is unobserved), and the adjudicator that
/// resolves messages the rules could not (or `None` when no sidecar is
/// configured).
type DecisionParts = (
    Arc<dyn ModelRouter>,
    Option<Arc<dyn DecisionAdvisor>>,
    Option<Arc<dyn IntentAdjudicator>>,
    Option<Arc<dyn PermissionClassifier>>,
    Option<Arc<dyn SecurityReviewer>>,
);

/// What the assembly needs that it cannot decide for itself.
///
/// The four owned values are the caller's answers to "which run, where, under
/// what configuration". The two optional ones are the injections above; `None`
/// means "decide it the way the binary does".
pub struct Inputs {
    pub session: SessionId,
    /// Where the filesystem boundary is rooted.
    pub workspace_root: PathBuf,
    /// Where the event log and the artifact store live.
    pub data_dir: PathBuf,
    pub resolved: ResolvedProfile,
    pub model: Option<SelectedProvider>,
    pub decisions: Decisions,
    /// The execution backend this run selected. Read from the host environment
    /// by the caller ([`crate::sandbox`]), not from the project configuration:
    /// a workspace says what it needs, not how much of the machine it gets.
    pub sandbox: SandboxMode,
    /// Whether a sandboxed command may reach the network. The same kind of host
    /// decision as `sandbox`, and ignored by the modes that have no network
    /// controls of their own.
    pub network_allowed: bool,
    /// Whether the loop runs the thinking pipeline at all. The binary passes
    /// true; [`judgment_arm`] then reads `AGENT_JUDGMENT` to pick the default
    /// deterministic gates, the full ledger, or neither.
    /// A test whose subject is another boundary states the premise here.
    pub judgment: bool,
}

/// Which advisor the loop runs with.
///
/// [`Decisions::Unobserved`] is a stack the binary never builds — the product
/// always assembles an advisor, even when no sidecar is configured, and that
/// advisor answers from the rule baseline. It is here because a test that claims
/// the shadow changed nothing needs the run that has no shadow to compare it
/// against, and because "the loop runs with no advisor" is a state the loop
/// itself has always had.
pub enum Decisions {
    /// Assemble the router and the advisor from the resolved configuration.
    FromConfiguration,
    /// No advisor at all: nothing observes the run's choices and no decision
    /// trace is written. The router still routes.
    Unobserved,
    /// A supplied independent reviewer and nothing else.
    ///
    /// The binary never builds this: it assembles whatever the configured
    /// sidecar gives it. It is here for the test that has to state the one fact
    /// the gate turns on — that a high-risk task was reviewed, and what the
    /// reviewer said (B9).
    Reviewing(Arc<dyn SecurityReviewer>),
}

/// Why the stack could not be assembled.
///
/// Every variant is a refusal to start. None of them is a run that failed at
/// something: an assembly that could not be completed has no run to report on,
/// which is why the binary turns all of them into `EXIT_DID_NOT_RUN`.
#[derive(Debug, thiserror::Error)]
pub enum StackError {
    /// Two providers contributed the same tool name.
    #[error("tool surface: {0}")]
    ToolSurface(String),
    /// No provider could be built for the configured model.
    #[error("model provider: {0}")]
    Model(#[from] ProviderConfigError),
    /// The session's own state sits inside a path its tools can write.
    #[error("unsafe agent data directory: {0}")]
    UnsafeDataDir(String),
    /// The configured decision backend this build will not honor.
    #[error("decision backend: {0}")]
    DecisionBackend(#[from] decisions::AssembleError),
    /// The control handlers this build hands the scheduler do not agree on who
    /// applies what — two of them claim one control name, or answer to one name.
    #[error("control handlers: {0}")]
    ControlHandlers(#[from] SchedulerError),
    /// The selected backend is not in this build (or its prerequisites are
    /// missing). A refusal to run, never a reason to fall back to a less
    /// confined one.
    #[error("execution sandbox {mode} is unavailable: {reason}")]
    SandboxUnavailable { mode: &'static str, reason: String },
    /// Broad process egress is only meaningful where a backend can bound the
    /// command's traffic. Accepting it elsewhere would claim a boundary the
    /// selected backend does not have.
    #[error(
        "AGENT_SANDBOX_NETWORK=internet requires AGENT_SANDBOX=app-container; {mode} cannot bound a command's traffic"
    )]
    NetworkRequiresAppContainer { mode: &'static str },
    /// `AGENT_JUDGMENT` names an arm this build does not know. Fail closed:
    /// a typo must not silently pick the expensive pipeline or the baseline.
    #[error("judgment mode '{0}' is not one of `on`, `gates` or `off`")]
    JudgmentMode(String),
    /// `AGENT_REDACT_HIGH_ENTROPY` names a policy this build does not know.
    /// Fail closed for the same reason: a typo must not quietly turn the
    /// detector off, nor start mangling results the reader asked for.
    #[error("redaction mode '{0}' is not one of `off`, `warn` or `redact`")]
    RedactionMode(String),
    /// The budget this run would derive cannot be honored by the model its
    /// route names: an explicit number larger than the model declares, or a
    /// configuration that leaves no room for an answer.
    #[error("budget for route {route}: {source}")]
    Budget {
        route: String,
        #[source]
        source: agent_config::ConfigError,
    },
    /// The user layer's `[network] allow` names something that is not an
    /// origin, or names one the tool would never reach (loopback, a private
    /// address, a wildcard). Fail closed: an entry the run cannot honor must
    /// not sit in the allowlist looking like permission.
    #[error("network allowlist: {0}")]
    NetworkAllowlist(String),
    /// The configuration chose a reasoning depth the route's model does not
    /// declare. Fail closed: a depth the provider never confirmed is a request
    /// it may reject mid-turn, or silently ignore while the run believes it was
    /// followed.
    #[error(
        "reasoning_effort for route {route}: `{requested}` is not one of the depths the model declares ({supported:?})"
    )]
    UnsupportedReasoningEffort {
        route: String,
        requested: ReasoningEffort,
        supported: Vec<ReasoningEffort>,
    },
}

/// Which part of the thinking pipeline a run gets.
///
/// The arms exist for the evaluation and for audit runs: `Gates` is the
/// product default (the deterministic refusals, without the ledger's tool and
/// advice), `Full` adds the ledger, and `Off` is the baseline that predates
/// the pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JudgmentArm {
    Full,
    Gates,
    Off,
}

impl JudgmentArm {
    /// The word `AGENT_JUDGMENT` accepts and a `self` child is told, so the two
    /// halves of one run name the same arm.
    fn as_flag(self) -> &'static str {
        match self {
            Self::Full => "on",
            Self::Gates => "gates",
            Self::Off => "off",
        }
    }
}

/// The secrets a tool argument may name, from `AGENT_TOOL_SECRETS`.
///
/// A comma-separated list of environment variable names. Host configuration
/// rather than project configuration, for the same reason the sandbox mode and
/// the model key are: a workspace says what it needs, not what the machine is
/// willing to hand it. Sorted and deduplicated so the capability layer reads
/// the same on every run that names the same set. Empty or unset means this run
/// resolves no references at all.
fn tool_secret_refs(raw: Option<&str>) -> Vec<SecretRef> {
    let mut names: Vec<String> = raw
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    names.into_iter().map(|name| SecretRef { source: "env".to_string(), name }).collect()
}

/// The host's list, narrowed by the user layer's `[secrets] allow`.
///
/// The user layer can only take names away (CONTRACT §7 #181). `None` there is
/// "the person wrote no section", which leaves the host's list as it is; an
/// empty list is a person who turned secret use off, and reads as exactly
/// that. Both are computed here rather than at each of the two places that ask
/// — the gateway that resolves and the prompt that tells the model what it may
/// name — because two lists that disagree would be a model told about a secret
/// the gateway would refuse.
pub(crate) fn effective_tool_secrets(
    raw: Option<&str>,
    user_allow: Option<&[String]>,
) -> Vec<SecretRef> {
    let host = tool_secret_refs(raw);
    let Some(narrow) = user_allow else {
        return host;
    };
    host.into_iter().filter(|secret| narrow.contains(&secret.name)).collect()
}

/// The high-entropy layer's setting, from `AGENT_REDACT_HIGH_ENTROPY`.
///
/// Host configuration, like the sandbox mode: whether to report or replace a
/// token nobody taught the redactor is a property of the machine and the
/// workspace being read, not of the workspace itself. Unset is `warn` — the
/// detector reports in the tool result's metadata and leaves the text alone.
fn high_entropy_from(raw: Option<&str>) -> Result<HighEntropy, StackError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(HighEntropy::Warn),
        Some(value) if value.eq_ignore_ascii_case("off") => Ok(HighEntropy::Off),
        Some(value) if value.eq_ignore_ascii_case("warn") => Ok(HighEntropy::Warn),
        Some(value) if value.eq_ignore_ascii_case("redact") => Ok(HighEntropy::Redact),
        Some(other) => Err(StackError::RedactionMode(other.to_string())),
    }
}

/// Read the arm from `AGENT_JUDGMENT` (default `gates`).
///
/// `enabled` is the caller's premise; `false` forces `Off` without reading the
/// environment, which is what a test that disables the pipeline means.
fn judgment_arm(enabled: bool) -> Result<JudgmentArm, StackError> {
    if !enabled {
        return Ok(JudgmentArm::Off);
    }
    match std::env::var("AGENT_JUDGMENT").ok().as_deref().map(str::trim) {
        None | Some("") => Ok(JudgmentArm::Gates),
        Some(value) if value.eq_ignore_ascii_case("on") || value.eq_ignore_ascii_case("full") => {
            Ok(JudgmentArm::Full)
        }
        Some(value) if value.eq_ignore_ascii_case("gates") => Ok(JudgmentArm::Gates),
        Some(value) if value.eq_ignore_ascii_case("off") => Ok(JudgmentArm::Off),
        Some(other) => Err(StackError::JudgmentMode(other.to_string())),
    }
}

/// What every route's model declares, discovered once at assembly.
///
/// Both maps are keyed `provider/model`. The snapshot takes the first — what a
/// model can hold is a fact worth reading back — while the budget resolver takes
/// the second, because it must know whether a window was discovered or guessed
/// before it can say where its own numbers came from.
struct DiscoveredCapabilities {
    by_route: BTreeMap<String, ModelCapabilities>,
    resolved: BTreeMap<String, ResolvedModelCapabilities>,
}

/// A discovered capability set should be named in the snapshot's audit
/// map. The source is as important as the numbers: a fallback that reads like
/// a provider fact is the failure this label prevents.
fn capability_source_label(source: ModelCapabilitySource) -> &'static str {
    match source {
        ModelCapabilitySource::Provider => "provider:/models",
        ModelCapabilitySource::Bundled => "bundled",
        ModelCapabilitySource::Fallback => "fallback",
    }
}

/// How a route is named in the audit trail.
fn route_key(route: &ModelRoute) -> String {
    format!("{}/{}", route.provider, route.model)
}

/// Ask the provider what each route's model can do.
///
/// A provider that cannot answer — no catalog, an unreachable endpoint, or no
/// discovery at all — is not a reason to run with no budget: this build's
/// conservative catalog answers instead, and the recorded source says the
/// numbers are a guess rather than a fact (CONTRACT §7 #137).
async fn discover_route_capabilities(
    provider: &Arc<dyn ModelProvider>,
    main: &ModelRoute,
    routes: &BTreeMap<String, ModelRoute>,
) -> DiscoveredCapabilities {
    let mut discovered =
        DiscoveredCapabilities { by_route: BTreeMap::new(), resolved: BTreeMap::new() };
    for route in std::iter::once(main).chain(routes.values()) {
        let key = route_key(route);
        // Two tiers pointed at one model are one question, asked once.
        if discovered.resolved.contains_key(&key) {
            continue;
        }
        let capabilities = provider
            .model_capabilities(&route.model)
            .await
            .unwrap_or_else(|_| agent_model_openai::capabilities_without_provider(&route.model));
        discovered.by_route.insert(key.clone(), capabilities.capabilities.clone());
        discovered.resolved.insert(key, capabilities);
    }
    discovered
}

/// The preset and nothing else: how a route nobody configured a budget for is
/// derived.
fn preset_only_policy(preset: agent_protocol::model::BudgetPreset) -> BudgetPolicy {
    BudgetPolicy { preset, ..BudgetPolicy::balanced() }
}

/// The reasoning depth this run asks for, and where that choice came from.
///
/// A profile's explicit value wins; otherwise the model's declared default;
/// otherwise `high`. A model that declares no depths at all is sent no field:
/// a fabricated value is a request the provider never promised to accept.
fn reasoning_effort_for(
    chosen: &Option<ReasoningEffort>,
    capabilities: &ResolvedModelCapabilities,
    route: &str,
) -> Result<(Option<ReasoningEffort>, &'static str), StackError> {
    let declared = &capabilities.capabilities.reasoning_efforts;
    if let Some(effort) = chosen {
        if !declared.contains(effort) {
            return Err(StackError::UnsupportedReasoningEffort {
                route: route.to_string(),
                requested: *effort,
                supported: declared.clone(),
            });
        }
        return Ok((Some(*effort), "explicit"));
    }
    if let Some(default) = capabilities.capabilities.default_reasoning_effort
        && declared.contains(&default)
    {
        return Ok((Some(default), "model_default"));
    }
    if declared.is_empty() {
        return Ok((None, "unsupported"));
    }
    Ok((Some(nearest_high(declared)), "default"))
}

/// `high`, or the deepest declared depth that does not exceed it.
///
/// The rule names `high` because that is the depth the shipped model reasons
/// at; a model that does not offer it is asked for the closest thing it does
/// offer, never for a depth it never declared.
fn nearest_high(declared: &[ReasoningEffort]) -> ReasoningEffort {
    declared
        .iter()
        .copied()
        .filter(|effort| *effort <= ReasoningEffort::High)
        .max()
        .unwrap_or_else(|| *declared.iter().min().expect("the caller ruled out an empty list"))
}

/// The assembled stack: one event store, one tool surface, and the kernel
/// services built over them.
///
/// A struct rather than a tuple because the commands are not interchangeable
/// readers of the same thing — `resume` needs the gateway's concrete type, and a
/// five-wide tuple makes every command site a line of underscores.
pub struct Runtime {
    pub scheduler: Scheduler,
    pub recovery: Recovery,
    pub resume: Resume,
    pub fork: Fork,
    pub approvals: Arc<ApprovalService>,
    /// The concrete guarded provider, not `dyn ToolGateway`: resuming a granted
    /// call goes around the policy question, and only this type can do that.
    pub gateway: Arc<GuardedToolProvider>,
    /// Kept so that `--events` can read back what a command wrote. Nothing else
    /// in the binary reaches for the store directly.
    pub store: Arc<JsonlEventStore>,
    /// The concrete bus, not `dyn LiveEventBus`: watching live output means
    /// subscribing, and subscribing is not something the loop's view of the bus
    /// needs to offer.
    pub live: Arc<InMemoryLiveEventBus>,
    /// The registry the surface reads on every call, so that a plugin
    /// withdrawn mid-run stops being offered. Held here because a caller that
    /// wants to register one has to reach the same object the gateway does.
    pub registry: Arc<PluginRegistry>,
    /// The tool surface the gateway guards, for callers that need to ask what
    /// is on it.
    pub tools: Arc<dyn ToolProvider>,
    /// The run's one artifact store: the MCP adapter and the gateway's own
    /// output offload both write here.
    pub artifacts: Arc<dyn ArtifactStore>,
    /// The snapshotter the gateway takes recovery points with (B8), kept so
    /// `agent rollback` restores through the same object rather than opening a
    /// second view of the snapshot index.
    pub snapshots: Arc<dyn WorkspaceSnapshotter>,
    /// The decision ledger, kept for the same reason: a rollback is a fact
    /// about this session, and it belongs in the session's stream. The gateway
    /// holds its own clone; this is the command's way in.
    pub permissions: Arc<PermissionService>,
    /// Structured checks, run against the same execution backend the tools
    /// use — so a check is confined, deadline-bounded and env-scrubbed exactly
    /// as a tool call is, and `agent verify` cannot become a way around the
    /// sandbox. It is a separate object rather than a tool because a check is
    /// not something the model may name or call.
    pub verifier: Arc<dyn CommandVerifier>,
    /// The children this process started and has not collected.
    ///
    /// Held here rather than inside the delegation tool because two callers
    /// share it: the tool starts a child and answers questions about it, and the
    /// command that owns the process drains it before exiting
    /// (`support::watch`). Handing the wrapper this object is also what keeps
    /// the drain from needing `Runtime: Sync` — it clones one `Arc`, not the
    /// whole stack.
    pub children: Arc<subagents::Children>,
}

impl Runtime {
    /// The configuration this stack froze for its runs.
    ///
    /// The same value the scheduler records as `profile/resolved`, readable
    /// before a run opens. Assembly always sets one — a stack that could not
    /// state what it would run under never starts — so this is not optional
    /// here even though the scheduler's field is.
    pub fn profile_snapshot(&self) -> &ResolvedProfileSnapshot {
        self.scheduler
            .profile_snapshot()
            .expect("an assembled stack always records the configuration it runs under")
    }
}

/// Whether `child` is the same path as `parent` or below it.
///
/// Existing ancestors are canonicalized so a missing data directory and a
/// symlinked workspace still compare as the paths they will be.
fn path_is_within(child: &Path, parent: &Path) -> bool {
    let child = canonicalize_with_missing(child);
    let parent = canonicalize_with_missing(parent);
    if cfg!(windows) {
        let child = child.to_string_lossy().to_lowercase();
        let parent = parent.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
        child == parent
            || child.starts_with(&format!("{parent}\\"))
            || child.starts_with(&format!("{parent}/"))
    } else {
        child.starts_with(parent)
    }
}

fn canonicalize_with_missing(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut missing: Vec<OsString> = Vec::new();
    let mut current = absolute.clone();
    loop {
        if let Ok(mut canonical) = std::fs::canonicalize(&current) {
            for component in missing.iter().rev() {
                canonical.push(component);
            }
            return canonical;
        }
        let Some(name) = current.file_name().map(ToOwned::to_owned) else {
            break;
        };
        missing.push(name);
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    absolute
}

/// The execution backend the selected mode names, or a refusal.
///
/// Fail closed: a mode this build has no backend for stops assembly. Falling
/// back to the local process would run the tools under a boundary nobody
/// selected, which is exactly the confusion a named sandbox exists to remove.
fn environment_for(
    mode: SandboxMode,
    workspace_root: &Path,
    data_dir: &Path,
    network_allowed: bool,
) -> Result<Arc<dyn ExecutionEnvironment>, StackError> {
    if network_allowed && mode != SandboxMode::WorkspaceSandbox {
        return Err(StackError::NetworkRequiresAppContainer { mode: sandbox::label(mode) });
    }
    match mode {
        SandboxMode::ReadOnly => Ok(Arc::new(LocalExecutionEnvironment::read_only(workspace_root))),
        SandboxMode::LocalProcess => {
            // The flag is parsed for every mode so a typo is caught, but this
            // backend has nothing to enforce it with: say so once, rather than
            // let a `deny` read as a boundary that is not there.
            if let Some(notice) =
                network_notice(mode, network_allowed, sandbox::network_is_explicit())
            {
                eprintln!("{notice}");
            }
            Ok(Arc::new(LocalExecutionEnvironment::new(workspace_root)))
        }
        SandboxMode::WorkspaceSandbox => {
            // The launcher is built here, before anything else: deriving the
            // package SID, checking that the machine's one-time setup ran, and
            // creating the sandbox's own directories are all refusals that must
            // happen before a store is opened. The workspace ACL grant is
            // deferred to the first spawn, because a command that never runs one
            // should not pay for a tree walk.
            let launcher = agent_sandbox_win::AppContainerLauncher::new(
                agent_sandbox_win::PROFILE_NAME,
                workspace_root,
                data_dir.join("sandbox"),
                network_allowed,
            )
            .map_err(|error| StackError::SandboxUnavailable {
                mode: sandbox::label(mode),
                reason: error.to_string(),
            })?;
            let launcher: Arc<dyn ProcessLauncher> = Arc::new(launcher);
            // The file operations go through the worker staged under the
            // sandbox root; the copy has to be made before the first spawn,
            // which is why the environment stages it here at assembly. The
            // launcher grants this directory with the rest of the sandbox, so
            // the container may execute it.
            let worker_dir = data_dir.join("sandbox").join("worker");
            Ok(Arc::new(SandboxedFileEnvironment::new(
                workspace_root,
                launcher,
                network_allowed,
                worker_dir,
            )))
        }
        SandboxMode::Container => Err(StackError::SandboxUnavailable {
            mode: sandbox::label(mode),
            reason: "this build ships no Docker backend".to_string(),
        }),
    }
}

/// The warning a host gets when its network policy has nothing to enforce it.
///
/// Only the local backend qualifies: it runs commands as the user, so a
/// command reaches the network whatever `AGENT_SANDBOX_NETWORK` says. And only
/// an explicit setting is worth answering — `deny` is the default, so warning
/// on the unset case would put a line on every run's stderr. Returned rather
/// than printed so the decision can be tested without capturing stderr.
fn network_notice(
    mode: SandboxMode,
    network_allowed: bool,
    explicit: bool,
) -> Option<&'static str> {
    match (mode, network_allowed, explicit) {
        (SandboxMode::LocalProcess, false, true) => Some(
            "sandbox: the local backend cannot restrict the network; \
             AGENT_SANDBOX_NETWORK=deny has no effect here",
        ),
        _ => None,
    }
}

/// The configured servers this run's sandbox can actually reach.
///
/// A stdio server needs a child process; an HTTP one needs the network. The
/// skip is said out loud: a server that is never started is otherwise
/// invisible until someone wonders why its tools are missing.
fn reachable_servers(
    servers: Vec<plugins::ServerSpec>,
    advertised: &[Capability],
) -> Vec<plugins::ServerSpec> {
    servers
        .into_iter()
        .filter(|server| {
            let needed = match &server.transport {
                McpTransport::Stdio { .. } => Capability::PROCESS_SPAWN,
                McpTransport::Http { .. } => Capability::NETWORK_REQUEST,
            };
            let available = advertised.contains(&Capability::new(needed));
            if !available {
                eprintln!(
                    "plugins: {} not started: the execution sandbox provides no {needed}",
                    server.name
                );
            }
            available
        })
        .collect()
}

/// Assemble the full stack over a single shared event store.
///
/// The configuration arrives already resolved: reading it (and refusing to start
/// when it does not resolve) belongs to the caller, because only the caller
/// knows whether there is a process to stop.
///
/// A delegation started through this assembly is **background**: every product
/// command that runs turns takes this, because a turn has a later step to read
/// the child's ending in. The two callers that run one call and stop —
/// `agent tool`, `agent approve`, `agent resume` — say so themselves through
/// [`assemble_with_delegation`].
pub async fn assemble(inputs: Inputs) -> Result<Runtime, StackError> {
    assemble_with_delegation(inputs, subagents::Delegation::Background).await
}

/// Assemble the stack, stating what a `subagent.run` call in it means.
///
/// The choice is the caller's rather than the configuration's because it is a
/// fact about the caller, not about the workspace: the same configuration driven
/// by a turn delegates in the background, and driven by `agent tool` it waits.
/// See [`subagents::Delegation`] for why the distinction is "who can still read
/// the answer" rather than a performance knob.
pub async fn assemble_with_delegation(
    inputs: Inputs,
    delegation: subagents::Delegation,
) -> Result<Runtime, StackError> {
    // What the configuration says is checked before the host is touched. A
    // typo in `[network] allow` is the person's to fix; probing the backend
    // first would report the machine's state and hide the configuration error
    // behind it.
    validate_before_backend(&inputs)?;
    // The backend is chosen before anything is built on it, and a backend this
    // build cannot supply stops assembly. Nothing below decides to use a less
    // confined one instead: that would run the tools under a boundary nobody
    // selected.
    let env = environment_for(
        inputs.sandbox,
        &inputs.workspace_root,
        &inputs.data_dir,
        inputs.network_allowed,
    )?;
    assemble_over(inputs, delegation, env).await
}

/// The refusals that do not depend on the host, made before a backend is built.
///
/// `assemble_over` repeats them for callers that supply their own backend: the
/// checks are a path comparison and a parse, so the second reading costs
/// nothing and the two entry points cannot disagree about what a valid
/// configuration is.
fn validate_before_backend(inputs: &Inputs) -> Result<(), StackError> {
    if path_is_within(&inputs.data_dir, &inputs.workspace_root) {
        return Err(StackError::UnsafeDataDir(format!(
            "{} is inside the model-writable workspace {}",
            inputs.data_dir.display(),
            inputs.workspace_root.display()
        )));
    }
    NetworkAllowlist::from_origins(&inputs.resolved.network_allow)
        .map_err(|error| StackError::NetworkAllowlist(error.to_string()))?;
    Ok(())
}

/// Assemble the stack over a backend the caller already built.
///
/// Every product path reaches this through [`assemble_with_delegation`], which
/// builds the backend [`Inputs::sandbox`] names and refuses when this build has
/// none. This entry point exists so a case whose subject is **the decision
/// chain** — approval, resume, refusal — can state the backend it runs over
/// without this build needing a real AppContainer on the machine: the
/// isolation floor asks the backend what it is, and a test that answers
/// "app-container" is a test about what the chain does once that question has
/// an isolating answer (stage B plan §9: a fake-backend case beside the
/// ignored real-run command). Nothing in `apps/agent` calls it.
pub async fn assemble_over(
    inputs: Inputs,
    delegation: subagents::Delegation,
    env: Arc<dyn ExecutionEnvironment>,
) -> Result<Runtime, StackError> {
    // The ledger, snapshots and artifact store are evidence about the run. If
    // any of them sits inside the model-writable workspace, the model can
    // rewrite the evidence, so assembly refuses before opening a store. The
    // network allowlist is validated in the same pass, so a caller that supplied
    // its own backend gets the same refusal as the product path.
    validate_before_backend(&inputs)?;

    let Inputs {
        session,
        workspace_root,
        data_dir,
        mut resolved,
        model,
        decisions,
        // The backend was built by the caller and is what every decision below
        // asks; what the host named is not read again here, because a second
        // reading is how a run comes to describe a confinement it does not
        // have.
        sandbox: _,
        network_allowed,
        judgment,
    } = inputs;

    let store = Arc::new(JsonlEventStore::new(&data_dir));

    let approvals = Arc::new(ApprovalService::new(store.clone()).with_session_scope(true));
    // What the gateway may resolve when a tool argument names a reference. The
    // same list is what the model is told it may name, one fact read once.
    let tool_secrets = effective_tool_secrets(
        std::env::var("AGENT_TOOL_SECRETS").ok().as_deref(),
        resolved.secret_allow.as_deref(),
    );
    // One redactor for the whole assembly: the loop and the tool boundary must
    // not disagree about whether a long mixed token is reported or replaced.
    let redactor = Redactor::new().with_high_entropy(high_entropy_from(
        std::env::var("AGENT_REDACT_HIGH_ENTROPY").ok().as_deref(),
    )?);
    // What this backend actually provides, read once before the environment is
    // handed out. The policy and the plugin surface both ask this question and
    // must get the same answer.
    let advertised = env.advertised_capabilities();
    // The mode the backend really is, read from the backend rather than from
    // the host's setting: the permission floor, the policy and the surface all
    // answer from what was built, so none of them can describe a confinement
    // the run does not have (CONTRACT §7 #179).
    let sandbox_mode = env.mode();
    // The policy is decided over what this run's backend actually advertises,
    // not over what the build can do in principle: a read-only run must refuse
    // a configured fs.write as unavailable rather than let a rule grant it.
    // Built here rather than beside the gateway because the tool surface asks
    // it one question too — which of its tools this run could never call — so a
    // note about the surface and the gate decide from one engine, not two.
    let policy = config::policy_engine(&resolved, &advertised);
    // The file boundary, built once, before anything that starts a process: the
    // configured working directory of a plugin or a backend is a path in a
    // configuration file and goes through the same guard as a path a tool is
    // handed. Building it here rather than next to the tool gateway lets both
    // surfaces below hold it to the boundary they already promise.
    let guard = ResourceGuard::new(Workspace {
        workspace_root: workspace_root.display().to_string(),
        writable_roots: vec![],
        external_directories: vec![],
    });
    // Routing and the judgment arm are decided here rather than beside the loop
    // because a `self` child is started before the loop exists: the child is
    // this binary re-run, and the three facts it cannot discover for itself —
    // which provider, which model, which arm — travel to it as arguments. A
    // child told a different arm than its parent would judge by different rules
    // than the run it belongs to. The selection itself is unchanged; it simply
    // moved ahead of the surface that quotes it.
    let selected = match model {
        Some(selected) => selected,
        None => providers::select(resolved.model.as_deref())?,
    };
    // The tiers the configuration named, pointed at the provider this run
    // selected. Every entry differs from `main` only in its model name: this
    // build speaks to one provider kind per run, and a route that named another
    // kind would be a claim nothing here can honor.
    let routes = providers::route_table(&selected.route, &resolved.model_tiers);
    // What each route's model says it can hold, asked once, before anything
    // derives a budget from it (CONTRACT §7 #137). The window a request may
    // carry, the completion cap, and the input working set are all functions of
    // these numbers; asking after the tool surface was built would mean the
    // offload limit and the trimmer running on a policy the model never agreed
    // to.
    let discovered =
        discover_route_capabilities(&selected.provider, &selected.route, &routes).await;
    let main_route = route_key(&selected.route);
    let main_capabilities = discovered
        .resolved
        .get(&main_route)
        .expect("the main route is discovered before every other");
    let budget_policy = BudgetPolicy {
        preset: resolved.budget.preset,
        // A smaller window a layer stated wins over the model's own; a larger
        // one is refused by the resolver rather than trusted.
        context_window_tokens: resolved.model_context_window,
        input_working_set_tokens: resolved.budget.max_input_tokens,
        completion_cap_tokens: resolved.budget.max_output_tokens,
        compaction_headroom_tokens: resolved.budget.compaction_headroom_tokens,
        retain_recent_tokens: resolved.budget.retain_recent_tokens,
        compact_at_percent: resolved.budget.compact_at_percent,
    };
    // An explicit value that cannot fit is a refusal to start, not a clamp: the
    // operator asked for numbers the model cannot honor, and the field that has
    // to change is theirs to change. The refusal names the route as well as the
    // field, because "completion_cap_tokens" is only actionable next to which
    // model it was asked of.
    let resolution = resolve_context_budget(main_capabilities, &budget_policy)
        .map_err(|source| StackError::Budget { route: main_route.clone(), source })?;
    let (reasoning_effort, reasoning_source) =
        reasoning_effort_for(&resolved.budget.reasoning_effort, main_capabilities, &main_route)?;
    // A compaction summary may be routed to a faster model, so its whole
    // budget — working set, completion cap, and reasoning depth — has to fit
    // *that* model rather than borrow the main one's. The preset carries over
    // because it is a cost choice about the run; the explicit numbers do not,
    // because they were chosen for the main model.
    let summary_selection = routes
        .get(ModelTier::Fast.as_str())
        .and_then(|route| discovered.resolved.get(&route_key(route)).map(|caps| (route, caps)));

    let (summary_resolution, summary_capabilities, summary_effort, summary_effort_source) =
        match summary_selection {
            Some((route, caps)) => {
                let resolution =
                    resolve_context_budget(caps, &preset_only_policy(resolved.budget.preset))
                        .map_err(|source| StackError::Budget { route: route_key(route), source })?;
                // A summary is its own request. Do not inherit the main
                // route's effort: the fast model may not even offer it.
                let (effort, source) = reasoning_effort_for(
                    &resolved.budget.reasoning_effort,
                    caps,
                    &route_key(route),
                )?;
                (resolution, caps, effort, source)
            }
            // With no fast route the summary is asked of the main model, so it
            // uses the main route's budget and the depth already chosen there.
            None => (resolution.clone(), main_capabilities, reasoning_effort, reasoning_source),
        };

    let context_budget = resolution.budget;
    let mut budget_sources = resolution.sources;
    budget_sources.insert("reasoning_effort".to_string(), reasoning_source.to_string());
    // The budget-source map is the snapshot's audit trail. Record the source
    // for every route's capability set, not only the main route's window: a
    // fallback remains visible even when an explicit window override makes the
    // derived `context_window_tokens` source say "explicit".
    for (route, capabilities) in &discovered.resolved {
        budget_sources.insert(
            format!("model_capabilities:{route}"),
            capability_source_label(capabilities.source).to_string(),
        );
    }
    resolved.budget.context = Some(context_budget);
    // The provider is asked for this cap, not for the build's old completion
    // default: a cap sized for prose is a cap that ends a reasoning model
    // mid-thought (CONTRACT §7 #131).
    resolved.budget.max_output_tokens = Some(context_budget.completion_cap_tokens);
    // The summary route's complete budget, frozen beside the main one so the
    // loop never has to guess which window its summary request must fit.
    resolved.budget.summary = Some(SummaryRouteBudget {
        context: summary_resolution.budget,
        reasoning_effort: summary_effort,
        supported_reasoning_efforts: summary_capabilities.capabilities.reasoning_efforts.clone(),
    });
    resolved.budget.summary_max_output_tokens =
        Some(summary_resolution.budget.completion_cap_tokens);
    for (field, source) in &summary_resolution.sources {
        budget_sources.insert(format!("summary.{field}"), source.clone());
    }
    budget_sources
        .insert("summary.reasoning_effort".to_string(), summary_effort_source.to_string());
    resolved.budget.reasoning_effort = reasoning_effort;
    // What the model declared it accepts, frozen beside the depth chosen from
    // it: output recovery may step down, and a lower depth the model never
    // offered would be a fabricated request rather than a cheaper one.
    resolved.budget.supported_reasoning_efforts =
        main_capabilities.capabilities.reasoning_efforts.clone();
    resolved.budget.budget_sources = budget_sources;
    resolved.model_capabilities = discovered.by_route;
    // The arms: `gates` (the default) keeps the deterministic refusals without
    // the ledger's tool and advice, `on` adds the ledger for audit and the
    // evaluation's full arm, and `off` is the baseline that predates the
    // pipeline. The binary passes `judgment: true`; a test may pass false to
    // state that it is not exercising the pipeline at all.
    let arm = judgment_arm(judgment)?;
    // What an in-process child can be told from here and what a `self` child
    // must be told on its command line (CONTRACT §7 #136). The program is this
    // executable, so the child is the same build the parent is; a binary that
    // cannot name itself starts no `self` child rather than guessing a path.
    // The child is told the provider this run selected, not the process
    // default: a web session may have chosen a different provider from the one
    // the server started with, and a delegation must not quietly fall back to
    // another model.
    let (child_provider, child_base_url) = providers::child_target(&selected.route);
    let self_facts = subagents::SelfFacts {
        program: std::env::current_exe().ok(),
        workspace_root: workspace_root.clone(),
        data_dir: data_dir.clone(),
        provider_kind: child_provider,
        model: Some(selected.route.model.clone()),
        base_url: child_base_url,
        network_allowed,
        judgment: arm.as_flag(),
        policy: policy.clone(),
    };
    // One tool surface over the built-in families and whatever the plugin
    // registry has been given, all on the same execution backend — so the file
    // boundary, the command deadline, and the output cap are the same ones
    // whichever tool is called.
    //
    // Everything that can refuse the run is built *before* a plugin is started
    // (AA-07). Starting an MCP server spawns a child process, and a later
    // refusal would leave that child with no owner: the binary ends the process
    // on assembly failure, and `std::process::exit` runs no destructors. The
    // order below is therefore: build and refuse first, start processes last.
    // What the log says about a plugin decides whether it is started at all —
    // a plugin the operator turned off at a previous boundary is a standing
    // decision, and the only thing that can hold it is the session log.
    //
    // The built-in families are built first, before any plugin is on the
    // surface, because registering one means asking whether the name it brings
    // is already the run's. The names are read off the providers themselves
    // rather than written down here, so the reserved list cannot drift from
    // what the built-ins actually offer.
    let verifier: Arc<dyn CommandVerifier> = Arc::new(EnvCommandVerifier::new(env.clone()));
    let fs_tools: Arc<dyn ToolProvider> = Arc::new(FsToolProvider::new(env));
    // The git tools read the repository in process, so they take the root
    // itself rather than the execution backend. Under the AppContainer
    // backend a spawned git cannot obtain a working directory at all; a reader
    // that already has one has no such problem.
    let git_tools: Arc<dyn ToolProvider> = Arc::new(GitToolProvider::new(workspace_root.clone()));
    // The searchable index the model gets as `memory.search`: the same
    // disposable read model `agent memory search` builds, over this session's
    // own log and bound to this session. Built here, beside the tools, so the
    // model's view and the operator's view are one index rather than two
    // definitions of "this session's history".
    let memory_index: Arc<dyn MemoryIndex> =
        Arc::new(SqliteMemoryIndex::open(store.clone(), data_dir.clone()));
    let memory_tools: Arc<dyn ToolProvider> =
        Arc::new(MemoryToolProvider::new(memory_index, session.clone()));
    // One page per call. The provider is built here rather than inside the fs
    // family because its address guard is its own: it refuses loopback and
    // private ranges before a request leaves the process, and that rule has
    // nothing to do with where files may be written. A run whose backend does
    // not advertise `network.request` — a read-only run — is not refused here:
    // the gateway drops the tool from the surface it offers, which is the same
    // answer every other built-in gets.
    //
    // Where it may go is the user layer's alone: an absent or empty `[network]
    // allow` reaches nothing at all. The entries are validated here, at
    // assembly, so a typo is a refusal to start rather than a call refused
    // mid-turn with the run believing it had egress.
    let allowlist = NetworkAllowlist::from_origins(&resolved.network_allow)
        .map_err(|error| StackError::NetworkAllowlist(error.to_string()))?;
    let web_tools: Arc<dyn ToolProvider> =
        Arc::new(WebToolProvider::new().with_allowlist(allowlist));
    // The built-in families are listed once. `reserved` is read off this list
    // and the composite is assembled from it, so a family cannot be added to
    // one and forgotten in the other.
    let mut builtin_families: Vec<Arc<dyn ToolProvider>> =
        vec![fs_tools, git_tools, memory_tools, web_tools];
    // Long-term memory is off unless the user configuration turned it on, and
    // when it is off no provider is built at all: a tool that is not on the
    // surface cannot be called by name, which is stronger than one that refuses.
    // The store is the data directory's one `memory.db`, the same file the
    // `agent memory` verbs write — the model and the person share it.
    if resolved.memory_enabled {
        // Whether *writes* are permitted is a policy question, and the gateway
        // answers it by dropping any tool whose capabilities every call would
        // fail. It is asked here only to say out loud what the model was not
        // offered: a recall that works beside a remember that cannot is a
        // difference a person should not have to discover at call time.
        let write = Capability::new(Capability::MEMORY_WRITE);
        if policy.evaluate(std::slice::from_ref(&write), &[]) == PolicyDecision::Deny {
            eprintln!(
                "memory: long-term memory is on, but {write} is refused in this run \
                 (see the policy and the sandbox); only memory.recall is offered"
            );
        }
        let facts: Arc<dyn MemoryStore> = Arc::new(SqliteMemoryStore::open(data_dir.clone()));
        builtin_families.push(Arc::new(MemoryFactsToolProvider::new(
            facts,
            session.clone(),
            Arc::new(crate::clock::now),
        )));
    }
    let mut reserved: BTreeSet<String> = builtin_families
        .iter()
        .flat_map(|provider| provider.definitions())
        .map(|definition| definition.name)
        .collect();
    // The loop's plan tool is not a provider's, so it is not in the list above,
    // but it is on the wire: a plugin that claimed the name would be offering a
    // tool the loop intercepts before any provider sees it.
    reserved.insert(agent_protocol::plan::TOOL_NAME.to_string());
    // The work state is the loop's second own tool, on the same terms.
    reserved.insert(agent_protocol::state::TOOL_NAME.to_string());
    // The configured backends, held to the workspace boundary the same way a
    // plugin's working directory is: a relative `cwd` resolves against the
    // workspace root, not the process, and one that lands outside is refused. A
    // refused backend is said out loud and left off the surface. It is resolved
    // *here*, before the reservation below, because whether the run has a
    // delegation tool at all depends on how many backends survived.
    //
    // A stdio backend is a child process, so a run whose sandbox provides no
    // `process.spawn` has none: admitting one would offer the model a tool that
    // can only ever fail, and the refusal would arrive at call time rather than
    // here, where it can still be read before the run starts. An in-process
    // backend is a turn in this process and needs no more than the run's
    // `subagent.spawn`, so a read-only run — which advertises that and not
    // `process.spawn` — admits it and drops the stdio backend beside it
    // (CONTRACT §7 #133).
    let (subagents_config, subagent_notes) =
        subagents::admit_backends(&resolved.subagents, &guard, &advertised);
    for note in &subagent_notes {
        eprintln!("subagents: {note}");
    }
    // The delegation tools are the run's too, but only in a run that has one:
    // reserving the names for a run with no backend would refuse a plugin names
    // nothing else is using. All three or none — `subagent.wait` with no
    // `subagent.run` is a tool whose every call must refuse, and a plugin
    // offering a *different* `subagent.wait` beside the run's own would be the
    // one thing worse than no name at all.
    if !subagents_config.is_empty() {
        reserved.insert(subagents::TOOL_NAME.to_string());
        reserved.insert(subagents::WAIT_TOOL_NAME.to_string());
        reserved.insert(subagents::STATUS_TOOL_NAME.to_string());
    }
    // One artifact store for the run, built here because two things reach for
    // it and they are built in this order: the MCP adapter, which offloads a
    // content block it cannot carry as text — an image, an audio clip — and the
    // gateway above every provider, which offloads output too large to sit in
    // the model's context. One store gives one answer to "where did that output
    // go?": a blob saved under a server's tool is the same kind of thing as one
    // saved by the kernel's own offload, and a reader holding a locator does
    // not have to know which of them wrote it.
    let artifacts: Arc<dyn ArtifactStore> =
        Arc::new(FsArtifactStore::new(data_dir.join("artifacts")));
    // The recovery point every workspace-changing call is made under (B8). One
    // snapshotter, built here beside the store its blobs live in: the gateway
    // takes the points and `agent rollback` restores them, and two of them
    // built in two places would be two answers to "where is snapshot 7?".
    let snapshots: Arc<dyn WorkspaceSnapshotter> = Arc::new(FsWorkspaceSnapshotter::new(
        workspace_root.clone(),
        artifacts.clone(),
        data_dir.join("snapshots"),
    ));
    let registry = Arc::new(PluginRegistry::new(store.clone()).with_reserved_tools(reserved));
    let servers = reachable_servers(plugins::server_specs(&resolved), &advertised);
    let suppressed = match plugins::suppressed(store.as_ref(), &session).await {
        Ok(suppressed) => plugins::Suppressed::ByTheLog(suppressed),
        Err(error) => {
            // Not fatal — refusing to start the run over a log that cannot be
            // read would be a bigger failure than the one being avoided — but
            // not open either. An empty set says "nothing was withdrawn", which
            // is the one thing a failed read cannot say, so the unreadable case
            // holds every configured plugin back instead.
            eprintln!("session log: {error}");
            plugins::Suppressed::Unreadable
        }
    };
    // A surface with one name on it twice is refused here rather than routed
    // by accident: which provider a call reached would otherwise turn on the
    // order of this list. The registry keeps the same promise for a plugin
    // registered later, so the surface cannot drift into a duplicate after it
    // has been built.
    builtin_families
        .push(Arc::new(RegistryToolProvider::new(registry.clone())) as Arc<dyn ToolProvider>);
    let builtins: Arc<dyn ToolProvider> = Arc::new(
        CompositeToolProvider::new(builtin_families)
            .map_err(|e| StackError::ToolSurface(e.to_string()))?,
    );
    // The surface, in two stages, because the delegation is built on the
    // built-ins rather than beside them. A fork repairs an inherited history by
    // asking each open call's `side_effect`, and the delegation's own fork has
    // no question about delegation in it — while a composite that held itself
    // cannot be constructed at all. So the built-ins are assembled first, the
    // delegation is given that, and the surface a caller sees is both.
    //
    // A run with no backend the boundary admitted has no delegation tool:
    // `subagent.run` with nothing behind it could only ever refuse, and a tool a
    // model can see but never use is worse than one that is not there. The
    // admitted list is what counts here, so a run whose every configured backend
    // was refused is a run with no delegation tool rather than one whose only
    // tool can name backends the guard already turned down.
    //
    // The registry of background children is built here, beside the tool that
    // fills it, and kept on the runtime so that the command owning this process
    // can drain it before exiting: a child whose process disappears with the
    // parent is a delegation the log says began and never ended.
    let children = Arc::new(subagents::Children::new());
    // Held as itself, not only behind `dyn ToolProvider`, because the end of this
    // function hands every in-process backend the run it will execute children
    // on — a thing only this type can be asked for.
    let subagent_tools: Option<Arc<subagents::SubagentToolProvider>> =
        if subagents_config.is_empty() {
            None
        } else {
            Some(Arc::new(subagents::SubagentToolProvider::new(
                store.clone(),
                builtins.clone(),
                session.clone(),
                &subagents_config,
                children.clone(),
                delegation,
                &self_facts,
            )))
        };
    // A backend the configuration named but this run could not start is said
    // out loud. It is not refused — the others still work — but a delegation
    // tool that silently lacks the backend an operator configured is worse than
    // one that says which and why.
    if let Some(tools) = &subagent_tools {
        for note in tools.notes() {
            eprintln!("subagents: {note}");
        }
    }
    let tools: Arc<dyn ToolProvider> = match &subagent_tools {
        None => builtins.clone(),
        Some(subagent_tools) => Arc::new(
            CompositeToolProvider::new(vec![
                builtins.clone(),
                subagent_tools.clone() as Arc<dyn ToolProvider>,
            ])
            .map_err(|e| StackError::ToolSurface(e.to_string()))?,
        ),
    };

    // The decision ledger every gateway below writes to, built once: one log,
    // one writer. A decision is written before the call runs, and a call whose
    // decision cannot be written does not run.
    let permissions = Arc::new(PermissionService::new(store.clone()));

    // Shadow decisions are assembled here, next to the provider they are built
    // from, and nowhere else decides which model a run talks to. They come
    // before the gateway because the gateway is handed the classifier they
    // build: the judge is a property of the assembly, decided once, rather than
    // something wired into a gate that has already been built.
    let (router, advisor, adjudicator, classifier, reviewer): DecisionParts = match decisions {
        Decisions::FromConfiguration => {
            let router = providers::router(selected.route.clone(), &routes);
            let stack = decisions::assemble(Arc::new(router), resolved.laya.clone())?;
            (stack.router, Some(stack.advisor), stack.adjudicator, stack.classifier, stack.reviewer)
        }
        // No advisor, but still a router: the loop is always given one, and a
        // run without an observation is a run whose choices are still routed.
        Decisions::Unobserved => {
            (Arc::new(providers::router(selected.route.clone(), &routes)), None, None, None, None)
        }
        // A reviewer and nothing else: the state a test needs to ask what the
        // completion gate does with a high-risk task when the judge says no.
        Decisions::Reviewing(reviewer) => (
            Arc::new(providers::router(selected.route.clone(), &routes)),
            None,
            None,
            None,
            Some(reviewer),
        ),
    };

    // One step's output is bounded by the window the run actually has: a
    // result larger than the working set cannot be compacted away afterwards,
    // because the newest group is kept whole. The gateway also decides what the
    // model is offered (`model_definitions`): the surface minus every tool this
    // policy could refuse for every possible call.
    let mut gateway = GuardedToolProvider::new(
        tools.clone(),
        // Kept as well as handed over: an in-process child's policy is
        // derived from this one, by narrowing it (CONTRACT §7 #133).
        policy.clone(),
        approvals.clone(),
        guard.clone(),
        artifacts.clone(),
    )
    .with_offload_limit(resolved.budget.tool_output_limit_bytes())
    .with_redactor(redactor.clone())
    .with_sandbox_mode(sandbox_mode)
    .with_secrets(Arc::new(EnvSecretProvider::new(
        tool_secrets.iter().map(|secret| secret.name.clone()),
    )))
    .with_permission_service(permissions.clone())
    .with_snapshotter(snapshots.clone());
    if let Some(classifier) = &classifier {
        gateway = gateway.with_permission_classifier(classifier.clone());
    }
    let gateway = Arc::new(gateway);
    // Which advisors this run has is said out loud when there is something to
    // say. The snapshot records the same list, but a run that attached a
    // sidecar that is down would otherwise only be visible in the trace of a
    // turn that already happened.
    for label in &resolved.decision_backends {
        eprintln!("decision backend: {label}");
    }

    // Only now is anything started. Every construction above can refuse the
    // run, and all of them have already had their chance — a child spawned
    // before them would outlive an assembly error (AA-07). The servers are
    // registered before the surface is handed to the gateway's callers, so the
    // first turn sees them.
    //
    // The handles come back and are kept. They are what makes a plugin
    // withdrawable *during* a run rather than only by editing a file and
    // restarting: the registry has always returned one per registration, and
    // this is the layer that stops throwing them away.
    let registered = plugins::register_configured(
        &registry,
        &session,
        &servers,
        &resolved.capability_set,
        &suppressed,
        &guard,
        &artifacts,
    )
    .await;
    for note in &registered.notes {
        eprintln!("plugins: {note}");
    }
    let handles = registered.handles;

    // Model deltas are published as live events, and `--events` subscribes to
    // them for the duration of a command: a delta is shown as it arrives and
    // never becomes a durable fact.
    let live_bus = Arc::new(InMemoryLiveEventBus::new(256));
    // History comes from the session log, never from a message array the loop
    // keeps. The engine is built here because this is the only layer allowed to
    // see both the loop's port and the projection behind it.
    //
    // The trimmer runs on the numbers the run resolved above, not on the
    // legacy `max_input_tokens` spelling: window, working set, trigger and
    // retention are one derivation, and splitting them here would let the
    // engine and the loop disagree about the window they protect.
    let engine = ProjectionContextEngine::new(store.clone(), &data_dir);
    let context =
        Arc::new(engine.with_context_policy(agent_context::trim::ContextPolicy::resolved(
            resolved.budget.context.expect("the context budget is resolved before the engine"),
        )));
    let suite: Arc<dyn ToolGateway> = gateway.clone();
    let mut loop_ =
        DefaultAgentLoop::new(selected.provider.clone(), suite, context.clone(), router.clone())
            .with_live_bus(live_bus.clone())
            .with_redactor(redactor.clone());
    if let Some(advisor) = advisor {
        loop_ = loop_.with_decisions(advisor);
    }
    match arm {
        JudgmentArm::Full => {}
        JudgmentArm::Gates => loop_ = loop_.without_ledger(),
        JudgmentArm::Off => loop_ = loop_.without_judgment(),
    }
    let loop_ = Arc::new(loop_);
    // The loop an in-process child runs on (CONTRACT §7 #133): this run's model,
    // history and routing, a surface holding only the read-only tools, and a
    // policy that refuses where the parent would stop to ask. All three narrow in
    // the same direction — a child turn is one nobody is watching, and a turn
    // that stopped for a person would stand paused forever.
    //
    // No shadow advisor: the advisor observes a session a person is driving, and
    // a child's choices are already recorded in its own log — a shadow there is a
    // second model call per step nobody asked for.
    let child_loop: Option<Arc<dyn AgentLoop>> =
        if subagent_tools.as_ref().is_some_and(|tools| tools.has_in_process()) {
            let surface: Arc<dyn ToolProvider> =
                Arc::new(crate::inprocess::ReadOnlySurface::new(builtins.clone()));
            let child_policy =
                crate::inprocess::never_asking(&policy, surface.as_ref(), &advertised);
            let mut child_gate = GuardedToolProvider::new(
                surface,
                child_policy,
                approvals.clone(),
                guard.clone(),
                artifacts.clone(),
            )
            .with_offload_limit(resolved.budget.tool_output_limit_bytes())
            .with_redactor(redactor.clone())
            // The child runs under the same backend as the parent, so the same
            // isolation floor applies to it.
            .with_sandbox_mode(sandbox_mode)
            // A delegated call is a tool call: it is decided and recorded
            // in the same ledger, so an audit of the session does not stop
            // at the thing that spawned work in it.
            .with_permission_service(permissions.clone());
            // A child's surface is read-only, but "read-only" is a claim about
            // the tools, not about the risk: a child that reached a boundary
            // action gets the same independent judgement the parent's gate
            // gives it.
            if let Some(classifier) = &classifier {
                child_gate = child_gate.with_permission_classifier(classifier.clone());
            }
            let child_gateway: Arc<dyn ToolGateway> = Arc::new(child_gate);
            let mut child = DefaultAgentLoop::new(
                selected.provider.clone(),
                child_gateway,
                context.clone(),
                router.clone(),
            )
            .with_live_bus(live_bus.clone())
            .with_redactor(redactor.clone());
            match arm {
                JudgmentArm::Full => {}
                JudgmentArm::Gates => child = child.without_ledger(),
                JudgmentArm::Off => child = child.without_judgment(),
            }
            Some(Arc::new(child))
        } else {
            None
        };
    // The configuration is frozen here, now that the route is known, and handed
    // to the scheduler so that the run records what it executed under before it
    // opens.
    // The capabilities the run is authorized under, kept for the one caller that
    // needs them after the snapshot has taken the resolved configuration: a
    // plugin registered by a control at a later boundary is registered under the
    // same grant the run started with, and it is checked against the registry by
    // the same gate either way.
    let capabilities = resolved.capability_set.clone();
    let snapshot = resolved.into_snapshot(selected.route.clone(), routes.clone());
    // The controls that turn a plugin off and back on are assembled next to the
    // registry that holds them, and handed to the scheduler — which applies them
    // at a turn boundary, never inside one. A run that started no plugins still
    // gets the handler: it is what refuses `plugin.disable` *by name* instead of
    // leaving the command looking accepted while nothing can ever happen.
    //
    // The capabilities are cloned, not moved: the snapshot has just taken the
    // same set, and a grant the run recorded as its own is also what a plugin
    // registered later has to be checked against.
    let controls: Vec<Arc<dyn ControlHandler>> = vec![Arc::new(plugins::PluginControl::new(
        registry.clone(),
        session.clone(),
        servers,
        capabilities,
        guard,
        artifacts.clone(),
        handles,
    ))];
    // What the model is told before it is asked anything. Resolved per run by
    // the scheduler, so an `AGENTS.md` edited while a session is open is what
    // the next turn executes under; the root is the same one the file boundary
    // was built over, so "the workspace" is one place in both places.
    let instructions = Arc::new(WorkspaceInstructions::new(workspace_root.clone()));
    let mut scheduler = Scheduler::new(store.clone(), loop_, snapshot.budget.max_steps)
        .with_profile_snapshot(snapshot)
        .with_control_handlers(controls)?
        .with_instructions(instructions)
        // The boundary the host chose, told to the model before it reaches it.
        // These are the same two facts the environment was built over, not a
        // second reading of the environment.
        .with_capability(TurnCapabilityFacts {
            sandbox: sandbox_mode,
            network_allowed,
            tool_secrets,
        });
    // The same sidecar that observes routes is asked what an unclear message
    // means — a second, independent call with its own bound context, never a
    // continuation of the executing session. No sidecar means no adjudicator,
    // and unclear messages then keep their turns unadjudicated.
    if let Some(adjudicator) = adjudicator {
        scheduler = scheduler.with_intent_adjudicator(adjudicator);
    }
    // The independent reviewer supplied by assembly: a sidecar when configured,
    // the deterministic rulebook (`rules/1`) when there is none. A caller that
    // supplies no reviewer leaves a high-risk task with no evidence to complete
    // on rather than a silence read as a pass (B9, CONTRACT §7 #183/#202).
    if let Some(reviewer) = reviewer {
        scheduler = scheduler.with_security_reviewer(reviewer);
    }
    // Every in-process backend is handed the run its children execute on: this
    // scheduler with the child's loop in place of the parent's, and the request's
    // own budget applied at each spawn on top of it. Done here because this run
    // is built from the scheduler — which is assembled after the tool surface the
    // backend is part of, so nothing earlier could hand it over.
    if let (Some(tools), Some(child_loop)) = (&subagent_tools, child_loop) {
        tools.install(Arc::new(scheduler.relooped(child_loop)));
    }
    let recovery = Recovery::new(store.clone(), tools.clone());
    let resume = Resume::new(store.clone(), approvals.clone(), gateway.clone());
    // The fork closes its child's interrupted tail with the same Recovery rules,
    // so the two share one tool surface rather than each building their own.
    let fork = Fork::new(store.clone(), tools.clone());

    Ok(Runtime {
        scheduler,
        recovery,
        resume,
        fork,
        approvals,
        gateway,
        store,
        live: live_bus,
        registry,
        tools,
        artifacts,
        snapshots,
        permissions,
        verifier,
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_layer_can_only_narrow_the_hosts_secrets() {
        // Two directions the same fact can go wrong: a name the user added and
        // the host never allowed must not become resolvable, and a section the
        // user wrote must not be ignored.
        let names = |secrets: Vec<SecretRef>| -> Vec<String> {
            secrets.into_iter().map(|secret| secret.name).collect()
        };

        // No section: the host's list as it stands.
        assert_eq!(names(effective_tool_secrets(Some("A,B"), None)), ["A", "B"]);

        // A section narrows, and a name only the user wrote resolves to
        // nothing — the host has to have allowed it too.
        assert_eq!(names(effective_tool_secrets(Some("A,B"), Some(&["B".to_string()]))), ["B"]);
        assert!(effective_tool_secrets(Some("A"), Some(&["C".to_string()])).is_empty());

        // An explicit empty list is a person turning secret use off.
        assert!(effective_tool_secrets(Some("A,B"), Some(&[])).is_empty());

        // No host list is no secrets, whatever the user layer says.
        assert!(effective_tool_secrets(None, Some(&["A".to_string()])).is_empty());
    }

    #[test]
    fn a_reasoning_default_without_a_declared_depth_is_not_sent() {
        let caps = ResolvedModelCapabilities {
            capabilities: ModelCapabilities {
                context_window_tokens: 1_000,
                max_output_tokens: 100,
                reasoning_efforts: Vec::new(),
                default_reasoning_effort: Some(ReasoningEffort::High),
            },
            source: agent_protocol::model::ModelCapabilitySource::Fallback,
        };
        let (effort, source) = reasoning_effort_for(&None, &caps, "route").unwrap();
        assert_eq!(effort, None);
        assert_eq!(source, "unsupported");
    }

    #[test]
    fn the_reasoning_depth_comes_from_the_profile_then_the_model_then_high() {
        let caps = |efforts: Vec<ReasoningEffort>, default: Option<ReasoningEffort>| {
            ResolvedModelCapabilities {
                capabilities: ModelCapabilities {
                    context_window_tokens: 1_000,
                    max_output_tokens: 100,
                    reasoning_efforts: efforts,
                    default_reasoning_effort: default,
                },
                source: agent_protocol::model::ModelCapabilitySource::Bundled,
            }
        };

        // A profile's explicit choice wins when the model declares it.
        let (effort, source) = reasoning_effort_for(
            &Some(ReasoningEffort::Low),
            &caps(vec![ReasoningEffort::Low, ReasoningEffort::High], None),
            "route",
        )
        .expect("a declared depth");
        assert_eq!((effort, source), (Some(ReasoningEffort::Low), "explicit"));

        // A depth the model never declared is refused, and the refusal names
        // the route so the operator knows which one asked.
        let error = reasoning_effort_for(
            &Some(ReasoningEffort::Max),
            &caps(vec![ReasoningEffort::Low], None),
            "route-x",
        )
        .unwrap_err();
        assert!(error.to_string().contains("route-x"), "{error}");

        // The model's own default is next, and only when it declared it.
        let (effort, source) = reasoning_effort_for(
            &None,
            &caps(vec![ReasoningEffort::Low, ReasoningEffort::High], Some(ReasoningEffort::Low)),
            "route",
        )
        .expect("the model's default");
        assert_eq!((effort, source), (Some(ReasoningEffort::Low), "model_default"));

        // With no default, the nearest depth at or below `high`.
        let (effort, source) = reasoning_effort_for(
            &None,
            &caps(vec![ReasoningEffort::Off, ReasoningEffort::Max], None),
            "route",
        )
        .expect("a depth to send");
        assert_eq!((effort, source), (Some(ReasoningEffort::Off), "default"));
    }

    #[test]
    fn the_fast_route_gets_its_own_complete_summary_budget() {
        // The main model holds a million tokens; the fast one that writes the
        // summary holds 131,072. The summary budget must be the fast model's
        // own — its working set, its cap, and a depth it declared — not the
        // main route's numbers borrowed wholesale.
        let fast = ResolvedModelCapabilities {
            capabilities: ModelCapabilities {
                context_window_tokens: 131_072,
                max_output_tokens: 8_192,
                reasoning_efforts: vec![ReasoningEffort::Low],
                default_reasoning_effort: Some(ReasoningEffort::Low),
            },
            source: agent_protocol::model::ModelCapabilitySource::Provider,
        };
        let resolution = resolve_context_budget(
            &fast,
            &preset_only_policy(agent_protocol::model::BudgetPreset::Balanced),
        )
        .expect("the fast budget resolves");
        assert_eq!(resolution.budget.input_working_set_tokens, 32_768);
        assert_eq!(resolution.budget.completion_cap_tokens, 8_192);
        assert_eq!(
            resolution.sources.get("input_working_set_tokens").map(String::as_str),
            Some("preset:balanced")
        );
        let (effort, _) = reasoning_effort_for(&None, &fast, "fast-route").expect("a depth");
        assert_eq!(effort, Some(ReasoningEffort::Low));
        // The main route keeps its own independent values.
        let main = ResolvedModelCapabilities {
            capabilities: ModelCapabilities {
                context_window_tokens: 1_048_576,
                max_output_tokens: 393_216,
                reasoning_efforts: vec![
                    ReasoningEffort::Low,
                    ReasoningEffort::High,
                    ReasoningEffort::Max,
                ],
                default_reasoning_effort: Some(ReasoningEffort::High),
            },
            source: agent_protocol::model::ModelCapabilitySource::Provider,
        };
        let main_resolution = resolve_context_budget(
            &main,
            &preset_only_policy(agent_protocol::model::BudgetPreset::Balanced),
        )
        .expect("the main budget resolves");
        assert_eq!(main_resolution.budget.completion_cap_tokens, 262_144);
        assert_eq!(main_resolution.budget.input_working_set_tokens, 262_144);
    }

    #[test]
    fn tool_secrets_are_a_sorted_deduplicated_env_list() {
        assert!(tool_secret_refs(None).is_empty());
        assert!(tool_secret_refs(Some("   ")).is_empty());

        let refs = tool_secret_refs(Some(" B_TOKEN , A_TOKEN,,B_TOKEN "));
        assert_eq!(
            refs,
            vec![
                SecretRef { source: "env".to_string(), name: "A_TOKEN".to_string() },
                SecretRef { source: "env".to_string(), name: "B_TOKEN".to_string() },
            ]
        );
    }

    /// A policy the selected backend cannot enforce is said out loud, once, at
    /// assembly — and only where it is true: the confinement backends do honour
    /// the flag, so they get no notice.
    #[test]
    fn a_network_policy_the_backend_cannot_enforce_is_announced() {
        assert!(network_notice(SandboxMode::LocalProcess, false, true).is_some());
        // The default `deny` says nothing: it is what every run has.
        assert!(network_notice(SandboxMode::LocalProcess, false, false).is_none());
        assert!(network_notice(SandboxMode::LocalProcess, true, true).is_none());
        assert!(network_notice(SandboxMode::WorkspaceSandbox, false, true).is_none());
        assert!(network_notice(SandboxMode::ReadOnly, false, true).is_none());
    }

    #[test]
    fn internet_requires_the_app_container_backend() {
        let dir = tempfile::tempdir().unwrap();
        let error = match environment_for(SandboxMode::LocalProcess, dir.path(), dir.path(), true) {
            Ok(_) => panic!("local must not accept broad network egress"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("app-container"), "{error}");
    }

    #[test]
    fn the_redaction_mode_is_warn_unless_told_otherwise_and_refuses_typos() {
        assert_eq!(high_entropy_from(None).unwrap(), HighEntropy::Warn);
        assert_eq!(high_entropy_from(Some("  ")).unwrap(), HighEntropy::Warn);
        assert_eq!(high_entropy_from(Some("OFF")).unwrap(), HighEntropy::Off);
        assert_eq!(high_entropy_from(Some("Warn")).unwrap(), HighEntropy::Warn);
        assert_eq!(high_entropy_from(Some("redact")).unwrap(), HighEntropy::Redact);

        match high_entropy_from(Some("warn-ish")) {
            Err(StackError::RedactionMode(value)) => assert_eq!(value, "warn-ish"),
            other => panic!("a typo must be refused, not defaulted: {other:?}"),
        }
    }

    #[test]
    fn a_backend_this_build_does_not_have_stops_assembly() {
        // The fallback that must never happen: a run that selected confinement
        // and got a local shell would enforce nothing while appearing to. The
        // refusal also says *why*, so the message can be acted on.
        let dir = tempfile::tempdir().unwrap();
        let error = environment_for(SandboxMode::Container, dir.path(), dir.path(), false)
            .err()
            .expect("a backend this build does not ship must not be built");
        match error {
            StackError::SandboxUnavailable { mode: "docker", reason } => {
                assert!(reason.contains("Docker"), "{reason}");
            }
            other => panic!("expected a docker refusal, got {other}"),
        }
    }

    #[tokio::test]
    async fn assembly_refuses_agent_state_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join(".agent-data");
        let error = match assemble(Inputs {
            session: agent_protocol::ids::SessionId::from_string("s"),
            workspace_root: dir.path().to_path_buf(),
            data_dir: data.clone(),
            resolved: agent_config::resolve(agent_config::Layers::default())
                .expect("the defaults resolve"),
            model: None,
            decisions: Decisions::Unobserved,
            sandbox: SandboxMode::LocalProcess,
            network_allowed: false,
            judgment: false,
        })
        .await
        {
            Ok(_) => panic!("the ledger cannot be inside the model-writable workspace"),
            Err(error) => error,
        };
        assert!(matches!(error, StackError::UnsafeDataDir(_)), "{error:?}");
        assert!(!data.exists(), "the refused state directory was created");
    }

    #[tokio::test]
    async fn a_bad_network_entry_is_refused_before_the_backend_is_probed() {
        // A configuration typo must not be reported as "this build has no
        // backend". The docker mode is unavailable on every build, so a test
        // that probed the backend first would see SandboxUnavailable here. This
        // is the ordering the product needs: the person can fix the line they
        // wrote without first installing something.
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut resolved =
            agent_config::resolve(agent_config::Layers::default()).expect("the defaults resolve");
        resolved.network_allow = vec!["https://docs.rs/serde".to_string()];

        let error = assemble(Inputs {
            session: agent_protocol::ids::SessionId::from_string("s"),
            workspace_root: workspace,
            data_dir: dir.path().join("data"),
            resolved,
            model: None,
            decisions: Decisions::Unobserved,
            sandbox: SandboxMode::Container,
            network_allowed: false,
            judgment: false,
        })
        .await
        .err()
        .expect("a bad allowlist must stop assembly");

        assert!(matches!(error, StackError::NetworkAllowlist(_)), "{error:?}");
    }

    #[tokio::test]
    async fn an_unavailable_sandbox_never_falls_back_to_local() {
        // The same refusal seen from the caller: `assemble` answers with the
        // named backend and nothing else. A run that asked for a container and
        // got a local process would enforce nothing while every line about it
        // still said `docker`, so there is no runtime to inspect here — the
        // refusal is the whole result.
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let error = assemble(Inputs {
            session: agent_protocol::ids::SessionId::from_string("s"),
            workspace_root: workspace,
            data_dir: dir.path().join("data"),
            resolved: agent_config::resolve(agent_config::Layers::default())
                .expect("the defaults resolve"),
            model: None,
            decisions: Decisions::Unobserved,
            sandbox: SandboxMode::Container,
            network_allowed: false,
            judgment: false,
        })
        .await
        .err()
        .expect("a backend this build does not ship must not be built");
        match error {
            StackError::SandboxUnavailable { mode: "docker", .. } => {}
            other => panic!("expected a docker refusal, got {other}"),
        }
    }

    #[test]
    fn an_available_backend_is_built_with_the_mode_it_was_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [SandboxMode::ReadOnly, SandboxMode::LocalProcess] {
            let env = environment_for(mode, dir.path(), dir.path(), false)
                .expect("this build has the backend");
            assert_eq!(env.mode(), mode);
        }
    }

    fn server(name: &str, transport: McpTransport) -> plugins::ServerSpec {
        plugins::ServerSpec {
            name: name.to_string(),
            version: "*".to_string(),
            requires: Vec::new(),
            timeout_ms: None,
            transport,
            schema: agent_config::SchemaPolicy::Strict,
        }
    }

    fn servers() -> Vec<plugins::ServerSpec> {
        vec![
            server(
                "stdio",
                McpTransport::Stdio {
                    command: "server".to_string(),
                    args: Vec::new(),
                    env: Vec::new(),
                    cwd: None,
                },
            ),
            server(
                "http",
                McpTransport::Http {
                    url: "https://example.invalid".to_string(),
                    headers: Vec::new(),
                },
            ),
        ]
    }

    #[test]
    fn a_read_only_run_starts_no_configured_server() {
        // Neither transport is reachable without a capability the read-only
        // backend lacks. Starting one anyway would spawn a child (or open a
        // socket) before the policy ever saw a tool call.
        let kept = reachable_servers(servers(), &SandboxMode::ReadOnly.advertised_capabilities());
        assert!(kept.is_empty(), "kept: {:?}", kept.iter().map(|s| &s.name).collect::<Vec<_>>());
    }

    #[test]
    fn a_local_run_keeps_both_transports() {
        let kept =
            reachable_servers(servers(), &SandboxMode::LocalProcess.advertised_capabilities());
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn the_judgment_arm_has_one_word_for_both_halves_of_a_run() {
        for (arm, flag) in
            [(JudgmentArm::Full, "on"), (JudgmentArm::Gates, "gates"), (JudgmentArm::Off, "off")]
        {
            assert_eq!(arm.as_flag(), flag);
        }
        // A disabled pipeline does not even read the environment: the caller
        // said off, and a stray variable cannot turn it back on.
        assert_eq!(judgment_arm(false).unwrap(), JudgmentArm::Off);
    }

    #[test]
    fn the_default_reasoning_depth_never_exceeds_high() {
        // The rule names `high`: the deepest declared depth that does not
        // exceed it wins, and a model that only offers deeper ones is asked
        // for its shallowest rather than for a depth it never declared.
        assert_eq!(
            nearest_high(&[ReasoningEffort::Off, ReasoningEffort::High, ReasoningEffort::Max]),
            ReasoningEffort::High
        );
        assert_eq!(
            nearest_high(&[ReasoningEffort::Low, ReasoningEffort::Max]),
            ReasoningEffort::Low
        );
        assert_eq!(nearest_high(&[ReasoningEffort::Max]), ReasoningEffort::Max);
        assert_eq!(nearest_high(&[ReasoningEffort::Off]), ReasoningEffort::Off);
    }

    #[test]
    fn a_path_inside_the_workspace_is_recognized_before_it_exists() {
        let temp = tempfile::tempdir().expect("a temporary directory");
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("the workspace");
        let inside = root.join("nested").join("not-yet-there.txt");
        assert!(path_is_within(&inside, &root), "a missing child is still inside");
        assert!(path_is_within(&root, &root), "a directory is within itself");
        assert!(!path_is_within(&temp.path().join("other"), &root), "a sibling is not inside");

        // A relative path is resolved against the current directory rather
        // than compared as text.
        let resolved = canonicalize_with_missing(std::path::Path::new("relative/child"));
        assert!(resolved.is_absolute(), "{}", resolved.display());
    }
}
