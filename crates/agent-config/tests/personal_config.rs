use agent_config::{Layers, UserConfig, resolve};

const PERSONAL: &str = include_str!("../../../examples/personal/config.toml");

fn resolved(profile: &str) -> agent_config::ResolvedProfile {
    let user = UserConfig::from_toml_str(PERSONAL).expect("personal config parses");
    resolve(Layers { user, profile_override: Some(profile.to_string()), ..Layers::default() })
        .expect("personal profile resolves")
}

#[test]
fn personal_profiles_resolve_with_narrow_defaults() {
    let safe = resolved("safe");
    assert!(
        !safe
            .capability_set
            .contains(&agent_protocol::permissions::Capability::new("process.spawn"))
    );

    let coding = resolved("coding");
    assert!(
        coding
            .capability_set
            .contains(&agent_protocol::permissions::Capability::new("process.spawn"))
    );
    assert_eq!(
        coding
            .policy
            .overrides
            .iter()
            .find(|d| d.capability.as_str() == "process.spawn")
            .unwrap()
            .decision,
        agent_protocol::permissions::PolicyDecision::Ask
    );

    let online = resolved("coding-online");
    assert!(
        online
            .capability_set
            .contains(&agent_protocol::permissions::Capability::new("network.request"))
    );
    assert_eq!(
        online
            .policy
            .overrides
            .iter()
            .find(|d| d.capability.as_str() == "network.request")
            .unwrap()
            .decision,
        agent_protocol::permissions::PolicyDecision::Allow
    );

    let research = resolved("research");
    assert!(
        research
            .capability_set
            .contains(&agent_protocol::permissions::Capability::new("network.request"))
    );
    assert_eq!(
        research
            .policy
            .overrides
            .iter()
            .find(|d| d.capability.as_str() == "network.request")
            .unwrap()
            .decision,
        agent_protocol::permissions::PolicyDecision::Ask
    );
}

/// The profile that trades per-action approval for one statement of intent.
///
/// Nothing in it may answer `ask`: a profile whose whole point is "do not stop
/// to ask" that still asked would be a run parked on a decision nobody is
/// watching. The completion criterion is what replaces the approval — it is the
/// check the run is judged by, and it must survive resolution.
#[test]
fn the_autonomous_profile_never_asks_and_names_its_own_criterion() {
    let autonomous = resolved("autonomous");

    assert!(
        autonomous
            .capability_set
            .contains(&agent_protocol::permissions::Capability::new("process.spawn"))
    );
    for override_ in &autonomous.policy.overrides {
        assert_ne!(
            override_.decision,
            agent_protocol::permissions::PolicyDecision::Ask,
            "{} must not ask in the autonomous profile",
            override_.capability.as_str()
        );
    }

    let completion = autonomous.completion.expect("the profile states what done means");
    assert_eq!(completion.kind, agent_protocol::profile::CompletionKind::Command);
    assert_eq!(completion.command.as_deref(), Some("cargo test --workspace"));
}
