// SPDX-License-Identifier: AGPL-3.0-only
use std::fs::{self, File};
use std::process::Command;

const CHILD: &str = "OZMA_MDNS_TEST_CHILD";

/// Re-exec just this test. Stdin holds the caller's network namespace open
/// across exec, so an inherited environment flag alone cannot skip isolation.
pub fn netns(test: &str, ipv6: bool) -> bool {
    if let Some(parent_user) = std::env::var_os(CHILD) {
        let parent_net = fs::read_link("/proc/self/fd/0").unwrap();
        assert!(parent_net.to_string_lossy().starts_with("net:["));
        assert_ne!(fs::read_link("/proc/self/ns/net").unwrap(), parent_net);
        assert_ne!(
            fs::read_link("/proc/self/ns/user").unwrap().as_os_str(),
            parent_user
        );

        // Only touch interfaces after verifying both namespace transitions.
        let setup = r#"
            ip link set lo up
            ip link set lo multicast on
            ip route add 224.0.0.0/4 dev lo
            if [ "$1" = ipv6 ]; then
                ip link add mv0 type veth peer name mv1
                ip addr add fd00:5353::1/64 dev mv0 nodad
                ip addr add fd00:5353::2/64 dev mv1 nodad
                ip link set mv0 up
                ip link set mv1 up
            fi
        "#;
        let status = Command::new("sh")
            .args(["-ec", setup, "mdns", if ipv6 { "ipv6" } else { "ipv4" }])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "private mDNS network setup failed: {status}"
        );
        return true;
    }

    let state = tempfile::tempdir().unwrap();
    let mut cmd = match std::env::var("OZMA_MDNS_TEST_SANDBOX").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("unshare") => {
            let mut cmd = Command::new("unshare");
            cmd.arg("-rn");
            cmd
        }
        Ok("lxc-unshare") => {
            // Map only the invoking user to uid 0 inside the new namespace.
            // Without -i, no host interfaces are moved into the network.
            let mut cmd = Command::new("lxc-unshare");
            cmd.args(["-s", "USER|NETWORK", "-u", "0", "--"]);
            cmd
        }
        other => panic!("unsupported OZMA_MDNS_TEST_SANDBOX: {other:?}"),
    };
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", state.path())
        .env("TMPDIR", state.path())
        .env(CHILD, fs::read_link("/proc/self/ns/user").unwrap());
    // Keep locally installed Python packages discoverable with a private HOME.
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("PYTHONUSERBASE", std::path::Path::new(&home).join(".local"));
    }
    cmd.env("PYTHONDONTWRITEBYTECODE", "1");
    for key in [
        "OZMA_MDNS_TEST_PYTHON",
        "PYTHONUSERBASE",
        "PYTHONPATH",
        "LD_LIBRARY_PATH",
        "PATH",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let status = cmd
        .stdin(File::open("/proc/self/ns/net").unwrap())
        .arg(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .status()
        .expect("private mDNS namespace launcher required");
    assert!(
        status.success(),
        "{test} failed in the private mDNS sandbox: {status}"
    );
    false
}
