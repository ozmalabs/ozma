use copilot_preview::{build_command, policy_enabled, COPILOT_TARGET, POLICY_ENV};
use std::os::unix::process::CommandExt;
use std::process::exit;
use std::env;

fn main() {
    let enabled = policy_enabled(env::var_os(POLICY_ENV).as_deref());
    let args = env::args_os().skip(1);
    let error = build_command(args, enabled).exec();
    eprintln!("copilot-preview: exec {COPILOT_TARGET} failed: {error}");
    exit(127);
}
