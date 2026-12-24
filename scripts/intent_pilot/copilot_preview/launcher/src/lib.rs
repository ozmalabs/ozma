//! Transparent pass-through launcher for the pinned Copilot CLI executable.
//!
//! The target is an explicit absolute path. It is never resolved through PATH,
//! and the launcher replaces itself with the target via `exec`, preserving
//! arguments, environment, working directory, file descriptors and terminal
//! behavior. The optional allocator environment is enabled only when the
//! caller explicitly sets the experiment opt-in variable to `disposable`.

use std::ffi::OsStr;
use std::process::Command;

/// Installed, unmodified Copilot CLI 1.0.129 executable pinned for this pilot.
pub const COPILOT_TARGET: &str =
    "/tmp/opencode/e-copilot/node_modules/@github/copilot-linux-x64/copilot";

/// Opt-in marker for the disposable allocator experiment.
pub const POLICY_ENV: &str = "COPILOT_PREVIEW_ALLOCATOR_POLICY";
pub const POLICY_VALUE: &str = "disposable";

/// Session-local glibc allocator controls applied only after explicit opt-in.
pub const POLICY_VARS: [(&str, &str); 2] = [
    ("MALLOC_ARENA_MAX", "2"),
    ("MALLOC_TRIM_THRESHOLD_", "131072"),
];

/// Only the exact disposable marker opts in; unset or any other value is stock.
pub fn policy_enabled(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new(POLICY_VALUE))
}

/// Construct the pass-through command without invoking a shell or PATH lookup.
pub fn build_command<I, S>(args: I, enabled: bool) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(COPILOT_TARGET);
    command.args(args);
    if enabled {
        for (key, value) in POLICY_VARS {
            command.env(key, value);
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    #[test]
    fn target_is_explicit_absolute_path() {
        assert!(Path::new(COPILOT_TARGET).is_absolute());
        assert_eq!(
            COPILOT_TARGET,
            "/tmp/opencode/e-copilot/node_modules/@github/copilot-linux-x64/copilot"
        );
    }

    #[test]
    fn opt_in_requires_exact_disposable_value() {
        assert!(policy_enabled(Some(OsStr::new("disposable"))));
        assert!(!policy_enabled(None));
        assert!(!policy_enabled(Some(OsStr::new(""))));
        assert!(!policy_enabled(Some(OsStr::new("1"))));
        assert!(!policy_enabled(Some(OsStr::new("Disposable"))));
        assert!(!policy_enabled(Some(OsStr::new("disposable "))));
    }

    #[test]
    fn disabled_policy_preserves_inherited_environment_only() {
        let command = build_command(["--version"], false);
        assert_eq!(command.get_program(), OsStr::new(COPILOT_TARGET));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--version")]
        );
        let explicit = command
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_owned(), value?.to_owned())))
            .collect::<Vec<_>>();
        assert!(explicit.is_empty(), "unexpected env: {explicit:?}");
    }

    #[test]
    fn enabled_policy_sets_exact_allocator_values() {
        let command = build_command(
            [
                OsString::from("--model"),
                OsString::from("claude-sonnet-4-6"),
            ],
            true,
        );
        assert_eq!(command.get_program(), OsStr::new(COPILOT_TARGET));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--model"), OsStr::new("claude-sonnet-4-6")]
        );
        let mut explicit = command
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_owned(), value?.to_owned())))
            .collect::<Vec<_>>();
        explicit.sort();
        assert_eq!(
            explicit,
            vec![
                (
                    OsString::from("MALLOC_ARENA_MAX"),
                    OsString::from("2")
                ),
                (
                    OsString::from("MALLOC_TRIM_THRESHOLD_"),
                    OsString::from("131072")
                ),
            ]
        );
    }
}
