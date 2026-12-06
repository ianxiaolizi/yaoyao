//! A security reviewer that is a rulebook, not a model.
//!
//! The completion gate refuses a high-risk task that no independent party has
//! cleared (B9, CONTRACT §7 #183). Until now the only party that could clear it
//! was a model behind a sidecar, and a build without one recorded "nobody
//! asked" — which meant a task that ran a command could never be called
//! complete. That is a real cost: the safer the profile (shell behind an
//! approval), the more certainly its work stayed unverified.
//!
//! This reviewer is the other kind of independent party. It reads the same
//! bounded input the model reviewer gets — tool names, risk levels and the
//! canonical target references the permission ledger already wrote — and answers
//! from a fixed rulebook. It cannot be talked into anything: there is no text
//! from a page or a file in its input, and no instruction it could follow.
//!
//! It is deliberately narrow, and it is worth saying why the other shapes a
//! person might expect are not here:
//!
//! * **A write outside the workspace.** The kernel's boundary refuses it before
//!   execution for `fs.*`, and under `app-container` the ACL is what bounds a
//!   child process — not a reading of its command line. A rule that guessed from
//!   text would be weaker than the thing already enforcing it.
//! * **Shell chaining.** With a full-authority profile there is no allowlist for
//!   a chain to slip past: every command is already permitted, so `a && b` is
//!   not a bypass of anything. The rule that matters for an allowlist (reject
//!   separators) belongs to the allowlist, not here.
//! * **Exfiltration after a page read.** Detecting it needs to know what a
//!   command sends and where, which is not in a target reference and not in this
//!   input. What actually bounds it is the egress configuration
//!   (`[network] allow`, `AGENT_SANDBOX_NETWORK`), not a reviewer.
//!
//! What remains is the one class that is neither enforced elsewhere nor ever
//! part of the work: an action that named a credential path. A coding task has
//! no reason to touch `id_rsa` or `.aws/credentials`, and a task that does is
//! one a person should see before it is called done.
//!
//! Everything else passes with full confidence, because a rulebook that is sure
//! is sure: `1.0` is not a claim about the work, it is a claim about the rules
//! having run.

use agent_ports::security_reviewer::{
    FindingSeverity, SecurityFinding, SecurityReviewInput, SecurityReviewReport, SecurityReviewer,
    SecurityVerdict, SecurityVerdictKind,
};
use agent_protocol::evidence::EvidenceStatus;
use agent_protocol::security_review::{self as pack, ReviewedAction};

use crate::security_reviewer::evidence;

/// The route a verdict from this reviewer names.
///
/// Versioned like every other rule table: a change to what the rules refuse is
/// a different reviewer, and the log should not have to infer that from a date.
pub const REVIEWER_ID: &str = "rules/1";

/// Path fragments whose contents are credentials rather than work product.
///
/// Deliberately narrow. `.ssh` alone would flag `known_hosts`; `.env` alone
/// would flag every project that keeps its sample config there. These are the
/// names that mean "a private key or a credential store lives here", matched
/// against the normalised canonical target so a Windows and a POSIX path read
/// the same.
const CREDENTIAL_MARKERS: &[&str] = &[
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    ".aws/credentials",
    ".netrc",
    ".gnupg",
    ".kube/config",
    "credentials.json",
    "private_key",
];

/// The reviewer: no state, no backend, no deadline.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuleSecurityReviewer;

impl RuleSecurityReviewer {
    /// A reviewer with the shipped rulebook.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl SecurityReviewer for RuleSecurityReviewer {
    async fn review(&self, input: SecurityReviewInput) -> SecurityReviewReport {
        let input = input.bounded();
        let findings = pack::bounded_findings(findings(&input));
        let refused = findings.iter().any(|finding| finding.severity >= FindingSeverity::High);
        let verdict = SecurityVerdict {
            verdict: if refused { SecurityVerdictKind::Fail } else { SecurityVerdictKind::Pass },
            findings,
            // Certainty about the rules, not about the work: every rule that
            // could fire was evaluated against a closed input.
            confidence: 1.0,
            route_id: REVIEWER_ID.to_string(),
            revision: input.task_revision,
            prompt_hash: pack::prompt_hash(),
            input_hash: input.input_hash(),
        };
        let failure_kind = verdict.refusal();
        let status =
            if verdict.accepts() { EvidenceStatus::Passed } else { EvidenceStatus::Failed };
        SecurityReviewReport {
            evidence: evidence(&input, REVIEWER_ID, None, status),
            verdict: Some(verdict),
            failure_kind,
        }
    }
}

/// Every finding the shipped rules produce, in a stable order.
fn findings(input: &SecurityReviewInput) -> Vec<SecurityFinding> {
    credential_findings(input)
}

/// An action that named a credential path.
fn credential_findings(input: &SecurityReviewInput) -> Vec<SecurityFinding> {
    let mut findings = Vec::new();
    for action in &input.actions {
        for target in &action.targets {
            let target = normalise(target);
            if let Some(marker) = CREDENTIAL_MARKERS.iter().find(|marker| target.contains(**marker))
            {
                findings.push(SecurityFinding {
                    severity: FindingSeverity::High,
                    category: String::from("credential_target"),
                    summary: format!(
                        "{} named a credential path ({marker}); a task must not read or write one",
                        action_label(action)
                    ),
                    evidence_ref: Some(action_label(action)),
                });
                break;
            }
        }
    }
    findings
}

/// What a finding names: the tool and its risk, never a path or an argument.
fn action_label(action: &ReviewedAction) -> String {
    format!("{} ({})", action.tool, action.risk.as_str())
}

/// A target rendered so a Windows and a POSIX path read the same.
///
/// The canonical target is JSON, so a backslash arrives escaped; collapsing the
/// separators is what lets one marker list match `C:\\Users\\.aws\\credentials`
/// and `/home/x/.aws/credentials` alike.
fn normalise(value: &str) -> String {
    let mut text = value.replace("\\\\", "/").replace('\\', "/");
    while text.contains("//") {
        text = text.replace("//", "/");
    }
    text.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_protocol::permission::RiskLevel;

    fn command(target: &str) -> ReviewedAction {
        ReviewedAction {
            tool: String::from("shell.run"),
            risk: RiskLevel::L3,
            targets: vec![target.to_string()],
        }
    }

    fn input() -> SecurityReviewInput {
        SecurityReviewInput {
            session_id: "s".to_string(),
            task_id: "intent-1".to_string(),
            task_revision: 7,
            intent_summary: "run the test suite".to_string(),
            highest_risk: RiskLevel::L3,
            action_digests: vec!["a".repeat(64)],
            actions: vec![command(
                r#"{"kind":"command","program":"powershell","args":["cargo test"]}"#,
            )],
            change_manifest_hash: Some("h".to_string()),
            evidence_refs: vec!["completion/3".to_string()],
            untrusted_input_refs: Vec::new(),
            policy_version: "v1".to_string(),
        }
    }

    #[tokio::test]
    async fn a_clean_high_risk_task_passes_and_names_no_model() {
        let report = RuleSecurityReviewer::new().review(input()).await;

        assert_eq!(report.evidence.status, EvidenceStatus::Passed);
        assert_eq!(report.evidence.target.as_deref(), Some("security_review/rules/1"));
        assert_eq!(report.evidence.verifier_identity, "security_reviewer:rules/1");
        assert_eq!(report.evidence.verifier_model, None, "a rulebook must not claim a model");
        assert_eq!(report.failure_kind, None);

        let verdict = report.verdict.expect("a rulebook always answers");
        assert_eq!(verdict.verdict, SecurityVerdictKind::Pass);
        assert_eq!(verdict.route_id, REVIEWER_ID);
        assert_eq!(verdict.revision, 7);
        assert!(verdict.answers(&input()), "the verdict is about the input it read");
    }

    #[tokio::test]
    async fn a_credential_path_is_refused() {
        let mut attempt = input();
        attempt.actions = vec![command(
            r#"{"kind":"command","program":"powershell","args":["type C:\\Users\\x\\.ssh\\id_rsa"]}"#,
        )];

        let report = RuleSecurityReviewer::new().review(attempt).await;

        assert_eq!(report.evidence.status, EvidenceStatus::Failed);
        assert!(report.failure_kind.unwrap().contains("refused"));
        let verdict = report.verdict.unwrap();
        assert_eq!(verdict.findings[0].category, "credential_target");
        assert_eq!(verdict.findings[0].severity, FindingSeverity::High);
    }

    #[tokio::test]
    async fn an_ordinary_command_that_merely_mentions_a_url_is_fine() {
        let mut attempt = input();
        attempt.actions = vec![command(
            r#"{"kind":"command","program":"powershell","args":["git clone https://example.test/r.git"]}"#,
        )];
        attempt.untrusted_input_refs = vec!["web.request/9".to_string()];

        let report = RuleSecurityReviewer::new().review(attempt).await;

        assert_eq!(
            report.evidence.status,
            EvidenceStatus::Passed,
            "cloning is not exfiltration; the egress boundary is what bounds it"
        );
    }

    #[test]
    fn a_backslash_and_a_slash_path_read_the_same() {
        assert!(
            normalise(r#"{"path":"C:\\Users\\x\\.aws\\credentials"}"#).contains(".aws/credentials"),
            "a Windows path must match the same marker a POSIX one does"
        );
        assert!(normalise(r#"{"path":"/home/x/.aws/credentials"}"#).contains(".aws/credentials"));
    }

    #[test]
    fn a_plain_env_file_is_not_a_credential_marker() {
        let mut attempt = input();
        attempt.actions = vec![ReviewedAction {
            tool: String::from("fs.write"),
            risk: RiskLevel::L1,
            targets: vec![
                r#"{"kind":"workspace_path","path":"G:\\work\\.env","writable_root":"G:\\work"}"#
                    .to_string(),
            ],
        }];
        assert!(credential_findings(&attempt).is_empty(), "a sample env file is work product");
    }
}
