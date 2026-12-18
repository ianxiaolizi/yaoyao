//! agent-sandbox-win: the Windows AppContainer process launcher.
//!
//! This is the one crate in the workspace that is allowed `unsafe` code
//! (`STYLE.md` §1). Containment is the product here, and Windows offers no safe
//! surface for a job object, a security-capability attribute list, or a DACL
//! edit. Every `unsafe` block carries a `// SAFETY:` line saying which API's
//! contract it is upholding; `undocumented_unsafe_blocks` is denied at the crate
//! root so a block without one fails the build.
//!
//! The crate implements [`agent_ports::process_launcher::ProcessLauncher`] and
//! nothing else. The workspace boundary, the command deadline, the output cap
//! and the environment allowlist stay in `agent-tools-fs`; moving them here
//! would give the second backend its own copy of the rules, which is how the
//! two copies start to disagree.
//!
//! Off Windows the crate is a refusal stub: constructing the launcher fails with
//! `BackendUnavailable`, so a selection can never fall through to an unconfined
//! process.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::fmt;

/// The profile name a run uses unless it is configured otherwise.
///
/// One name for the machine: the SID is derived from it, the ACLs are granted to
/// that SID, and `agent sandbox setup` is idempotent against it.
pub const PROFILE_NAME: &str = "yaoyao.Agent.Sandbox";

/// What `agent sandbox setup` did.
#[derive(Debug, Clone)]
pub struct SetupReport {
    pub profile: String,
    pub sid: String,
    /// False when the profile already existed; setup is idempotent.
    pub created: bool,
    /// Whether the package SID can read and write the null device.
    pub nul_granted: bool,
    /// The directories that were granted read-and-execute, as spelled.
    pub granted: Vec<String>,
    /// Machine-wide ancestors granted traverse-only for workspaces below them.
    pub traversed: Vec<String>,
}

/// What the machine currently offers the backend.
///
/// Read-only: deriving a SID and reading a DACL touch nothing.
#[derive(Debug, Clone)]
pub struct Status {
    pub profile: String,
    pub sid: String,
    /// Whether the null-device grant `setup` installs is present. Setup is the
    /// only thing that puts it there, but the grant does not survive a reboot:
    /// the kernel resets the null device's security descriptor at boot. Absence
    /// therefore means "not in place", not necessarily "never run".
    pub nul_granted: bool,
    /// Machine-wide ancestors whose traversal grant the elevated setup installs.
    /// These cannot be repaired from a normal process, so a missing entry here
    /// is a readiness failure even when `nul_granted` is true.
    pub traverse: Vec<TraverseGrant>,
}

/// One machine-wide ancestor directory and whether its traversal grant is in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraverseGrant {
    /// The directory as shown to the user (for example `C:\Users`).
    pub path: String,
    /// Whether an allow ACE for the package SID carries both `FILE_TRAVERSE`
    /// and `FILE_READ_ATTRIBUTES`.
    pub granted: bool,
}

impl Status {
    /// Whether every machine-level readiness gate the status probe can see is
    /// satisfied. The launcher also grants workspace ancestors below the
    /// machine-wide roots on its first spawn; those are not part of this claim.
    pub fn is_ready(&self) -> bool {
        self.nul_granted && self.traverse.iter().all(|grant| grant.granted)
    }

    /// The machine-wide ancestors whose traversal grant is missing, in the
    /// order the probe reported them.
    pub fn missing_traverse(&self) -> Vec<&str> {
        self.traverse
            .iter()
            .filter(|grant| !grant.granted)
            .map(|grant| grant.path.as_str())
            .collect()
    }
}

/// Why setup or a status probe could not answer.
#[derive(Debug, Clone)]
pub struct SetupError(String);

impl SetupError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SetupError {}

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{AppContainerLauncher, KillOnCloseJob, setup, status};

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::{AppContainerLauncher, KillOnCloseJob, setup, status};

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(path: &str, granted: bool) -> TraverseGrant {
        TraverseGrant { path: path.to_string(), granted }
    }

    #[test]
    fn a_missing_traverse_grant_is_not_ready_even_with_the_null_device() {
        let mut status = Status {
            profile: PROFILE_NAME.to_string(),
            sid: "S-1-15-2-test".to_string(),
            nul_granted: true,
            traverse: vec![grant(r"C:\ProgramData", true), grant(r"C:\Users", false)],
        };
        assert!(!status.is_ready());
        assert_eq!(status.missing_traverse(), vec![r"C:\Users"]);

        status.traverse[1].granted = true;
        assert!(status.is_ready());
        assert!(status.missing_traverse().is_empty());
    }

    #[test]
    fn a_missing_null_device_grant_is_not_ready() {
        let status = Status {
            profile: PROFILE_NAME.to_string(),
            sid: "S-1-15-2-test".to_string(),
            nul_granted: false,
            traverse: vec![grant(r"C:\Users", true), grant(r"C:\ProgramData", true)],
        };
        assert!(!status.is_ready());
    }
}
