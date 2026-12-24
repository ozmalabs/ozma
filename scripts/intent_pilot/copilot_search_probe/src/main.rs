//! Silent Linux exec bridge from a PATH `rg` entry to `/usr/bin/rg`.
//!
//! The bridge replaces itself with `/usr/bin/rg`, forwarding the argument
//! vector, inherited standard streams, working directory, environment, and
//! exit status. It performs no logging, reads no environment variables, and
//! inspects neither arguments nor output.

#![forbid(unsafe_code)]

#[cfg(not(target_os = "linux"))]
compile_error!("this bridge is intentionally Linux-only");

use std::env;
use std::os::unix::process::CommandExt;
use std::process::{self, Command};

const REAL_RG: &str = "/usr/bin/rg";

fn main() {
    let mut args = env::args_os();
    let _ = args.next();

    // `exec` replaces this process on success. Standard streams, working
    // directory, and environment retain their inherited values.
    // `exec` returns only on failure. Never emit diagnostics: exit silently
    // when the fixed target cannot be executed.
    let _ = Command::new(REAL_RG).args(args).exec();
    process::exit(127);
}
