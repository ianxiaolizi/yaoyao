//! Decision assembly: who routes, and who is asked for a shadow opinion.
//!
//! The construction itself lives in `agent_decision::shadow_for`, so the
//! acceptance tests exercise the same assembly this binary runs. What belongs
//! here is the decision that function deliberately does not make: which
//! vendors this build has. It is the app layer that knows `agent-decision-laya`
//! exists, and `agent-decision` that keeps not knowing.

use std::sync::Arc;

use agent_config::ResolvedLaya;
use agent_decision_laya::{LayaConfig, LayaConfigError, LayaDecisionProvider};
use agent_ports::decision::{DecisionAdvisor, FastDecisionProvider};
use agent_ports::intent_adjudication::IntentAdjudicator;
use agent_ports::model_router::ModelRouter;
use agent_ports::permission_classifier::PermissionClassifier;
use agent_ports::security_reviewer::SecurityReviewer;

/// Why the shadow stack could not be assembled.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AssembleError {
    #[error("decision backend 'laya' cannot be built: {0}")]
    Laya(#[from] LayaConfigError),
}

/// The router a run executes with, the advisor that observes its choices, and
/// the adjudicator that resolves messages the rules could not.
///
/// The adjudicator is `None` when no sidecar was configured. Every other field
/// is always present: the loop is always given a router, and a configured run
/// is always given an advisor.
pub struct DecisionStack {
    pub router: Arc<dyn ModelRouter>,
    pub advisor: Arc<dyn DecisionAdvisor>,
    pub adjudicator: Option<Arc<dyn IntentAdjudicator>>,
    /// Who judges a boundary action when the policy does not refuse it.
    ///
    /// `None` when no sidecar is configured: the build has no judge, and the
    /// record says so by naming no trace. Only a judge that is installed and
    /// fails to answer stops the call for a person (B3, CONTRACT §7 #177).
    pub classifier: Option<Arc<dyn PermissionClassifier>>,
    /// Who reviews the L2/L3 actions a task ran, before its answer may be
    /// delivered (B9).
    ///
    /// A sidecar reviewer when one is configured, and the deterministic
    /// [`agent_decision::rule_reviewer::RuleSecurityReviewer`] otherwise. The
    /// rulebook is not a fallback in the sense of a weaker substitute: it is a
    /// reviewer that cannot be asked to follow anything, and a build with no
    /// sidecar no longer records "nobody asked" and refuses every high-risk
    /// completion. A high-risk task can now be cleared by rules that only ever
    /// refuse the shapes they can prove.
    pub reviewer: Option<Arc<dyn SecurityReviewer>>,
}

/// Wrap `router` with the shadow advisor.
///
/// The sidecar is built here, once, at startup — not lazily on the first turn.
/// A configuration this build will not honor (an endpoint that is not loopback,
/// a threshold outside the unit interval) is therefore a refusal to start, with
/// the offending value in the message, rather than a backend that fails
/// invisibly on every turn of a session that has already begun.
///
/// What this does **not** do is check that the sidecar is up. Reachability is
/// not the adapter's to decide, and asking once at startup would answer the
/// wrong question: a sidecar that is down now and up at the first turn is a
/// backend that will be asked and will answer. A turn where it is unreachable
/// records `unavailable` next to the rule baseline's answer, which is exactly
/// what the trace is for — and the run continues.
pub fn assemble(
    router: Arc<dyn ModelRouter>,
    laya: Option<ResolvedLaya>,
) -> Result<DecisionStack, AssembleError> {
    let mut backends: Vec<Arc<dyn FastDecisionProvider>> = Vec::new();

    if let Some(laya) = laya {
        let mut config = LayaConfig::new(laya.url);
        config.model = laya.model;
        config.threshold = laya.threshold;
        backends.push(Arc::new(LayaDecisionProvider::new(config)?));
    }

    // The adjudicator is built from the same backend the shadow trace is, and
    // before `shadow_for` takes ownership of the list. It is the same sidecar,
    // not the same call: each adjudication is a separate request with its own
    // bounded input, and it never sees the executing session's history.
    let adjudicator =
        agent_decision::intent_adjudication::adjudicator_for(backends.first().cloned());
    // The classifier is built from the same backend list and by the same rule:
    // a build with no independent judge says so by leaving this `None`, and the
    // gate then asks a person instead of assuming silence is consent.
    let classifier =
        agent_decision::permission_classifier::classifier_for(backends.first().cloned());
    // The reviewer is built from the same backend list by the same rule, and for
    // a stronger version of the same reason: a classifier that cannot answer asks
    // a person, while a reviewer that cannot answer blocks the delivery. Unlike
    // the classifier, a reviewer is never absent: with no sidecar the rulebook
    // reviews, so a high-risk task can still be called complete (B9).
    let reviewer: Option<Arc<dyn SecurityReviewer>> =
        agent_decision::security_reviewer::reviewer_for(backends.first().cloned()).or_else(|| {
            Some(Arc::new(agent_decision::rule_reviewer::RuleSecurityReviewer::new())
                as Arc<dyn SecurityReviewer>)
        });
    let (router, advisor) = agent_decision::shadow_for(router, backends);
    Ok(DecisionStack { router, advisor, adjudicator, classifier, reviewer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_decision::TableModelRouter;
    use agent_ports::model_router::{ModelRoute, ModelTier};

    fn route() -> ModelRoute {
        ModelRoute::new(ModelTier::Main, "openai-compat", "m")
    }

    /// One route, for the tests that are not about routing.
    fn one_route() -> Arc<dyn ModelRouter> {
        Arc::new(TableModelRouter::new(route()))
    }

    #[test]
    fn a_run_with_no_sidecar_configured_assembles_without_one() {
        let stack = assemble(one_route(), None).expect("no sidecar is no problem");
        // Nothing to assert about the advisor's insides from here; what matters
        // is that the call is total and needs no configuration — and that no
        // sidecar means no adjudicator rather than a broken one.
        assert!(stack.adjudicator.is_none());
    }

    /// The reviewer B9 depends on exists even when no sidecar does.
    ///
    /// Without this the completion gate had no one to ask, and a task that ran
    /// a command — every real coding task — could never be called complete. The
    /// rulebook answers from the input alone, so the property is testable here.
    #[tokio::test]
    async fn a_run_with_no_sidecar_still_has_an_independent_reviewer() {
        use agent_protocol::evidence::EvidenceStatus;
        use agent_protocol::permission::RiskLevel;
        use agent_protocol::security_review::SecurityReviewInput;

        let stack = assemble(one_route(), None).expect("no sidecar is no problem");
        let reviewer = stack.reviewer.expect("a reviewer is never absent");
        let report = reviewer
            .review(SecurityReviewInput {
                session_id: "s".to_string(),
                task_id: "intent-1".to_string(),
                task_revision: 1,
                intent_summary: "run the tests".to_string(),
                highest_risk: RiskLevel::L3,
                action_digests: vec!["a".repeat(64)],
                actions: Vec::new(),
                change_manifest_hash: None,
                evidence_refs: vec!["completion/2".to_string()],
                untrusted_input_refs: Vec::new(),
                policy_version: "v1".to_string(),
            })
            .await;

        assert_eq!(report.evidence.target.as_deref(), Some("security_review/rules/1"));
        assert_eq!(report.evidence.status, EvidenceStatus::Passed);
        assert_eq!(report.evidence.verifier_model, None, "a rulebook names no model");
    }

    #[test]
    fn a_sidecar_the_adapter_will_not_dial_stops_the_command() {
        // The refusal the config layer cannot make: it checks that a URL was
        // written, not what this build is willing to connect to.
        let error = assemble(
            one_route(),
            Some(ResolvedLaya {
                url: "http://laya.internal:8000".to_string(),
                model: None,
                threshold: None,
            }),
        )
        .err()
        .expect("a remote endpoint is refused");

        assert!(matches!(error, AssembleError::Laya(_)), "{error}");
        assert!(error.to_string().contains("decision backend 'laya'"), "{error}");
    }

    #[test]
    fn a_configured_sidecar_assembles_with_its_parameters() {
        let stack = assemble(
            one_route(),
            Some(ResolvedLaya {
                url: "http://127.0.0.1:8231".to_string(),
                model: Some("multilingual".to_string()),
                threshold: Some(0.6),
            }),
        )
        .expect("a loopback endpoint is what this build dials");
        // The configured sidecar is what answers unclear messages; a stack
        // without one would leave every ambiguity to the person.
        assert!(stack.adjudicator.is_some());
    }
}
