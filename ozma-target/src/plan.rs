use serde::{Deserialize, Serialize};

use crate::catalog::{default_rust_target, DeployRole, HardwareSpec};

fn default_true() -> bool {
    true
}

/// Optional user overrides applied on top of a [`HardwareSpec`] when planning a build.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildOverrides {
    /// Deployment role (`node`, `controller`, or `both`).
    #[serde(default)]
    pub role: DeployRole,
    /// Override the Cargo `--target` triple (e.g. `riscv64gc-unknown-linux-musl`).
    #[serde(default)]
    pub rust_target: Option<String>,
    /// Force `cross` (`Some(true)`) or `cargo` (`Some(false)`). `None` auto-detects cross-compilation.
    #[serde(default)]
    pub use_cross: Option<bool>,
    /// Build in `--release` mode (defaults to `true`).
    #[serde(default = "default_true")]
    pub release: bool,
    /// Force `--no-default-features` (`Some(true)`), keep defaults (`Some(false)`), or auto-tune (`None`).
    #[serde(default)]
    pub no_default_features: Option<bool>,
    /// Additional Cargo `--features` to enable for `ozma-node`.
    #[serde(default)]
    pub features: Vec<String>,
    /// Extra arguments appended to the Cargo/`cross` build invocation.
    #[serde(default)]
    pub extra_cargo_args: Vec<String>,
    /// Override `ozma-node --profile` (`hardware`, `vm`, or `desktop`).
    #[serde(default)]
    pub node_profile: Option<String>,
    /// Extra arguments appended to the `ozma-node` runtime invocation.
    #[serde(default)]
    pub extra_node_args: Vec<String>,
}

impl Default for BuildOverrides {
    fn default() -> Self {
        Self {
            role: DeployRole::Node,
            rust_target: None,
            use_cross: None,
            release: true,
            no_default_features: None,
            features: Vec::new(),
            extra_cargo_args: Vec::new(),
            node_profile: None,
            extra_node_args: Vec::new(),
        }
    }
}

/// Resolved Cargo build invocation, `ozma-node` runtime flags, and controller commands.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildPlan {
    pub board_id: String,
    pub board_name: String,
    #[serde(default)]
    pub role: DeployRole,
    pub rust_target: String,
    #[serde(default)]
    pub docker_platform: String,
    pub cargo_bin: String,
    pub use_cross: bool,
    pub release: bool,
    pub no_default_features: bool,
    pub features: Vec<String>,
    pub cargo_args: Vec<String>,
    pub node_profile: String,
    pub node_args: Vec<String>,
    #[serde(default)]
    pub controller_commands: Vec<String>,
    pub constrained_ram: bool,
    pub notes: Vec<String>,
}

/// Plans an `ozma-node` build and runtime configuration for `spec` using the current host target.
pub fn plan_build(spec: &HardwareSpec, overrides: &BuildOverrides) -> BuildPlan {
    let host_target = default_rust_target(std::env::consts::ARCH, std::env::consts::OS);
    plan_build_with_host(spec, overrides, host_target)
}

/// Plans an `ozma-node` and/or `ozma-controller` deployment using an explicit `host_target` triple.
pub fn plan_build_with_host(
    spec: &HardwareSpec,
    overrides: &BuildOverrides,
    host_target: &str,
) -> BuildPlan {
    let role = overrides.role;
    let rust_target = overrides
        .rust_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| spec.effective_rust_target());
    let docker_platform = spec.effective_docker_platform();

    let constrained_ram = spec.ram_mb <= 1024;
    let mut notes = Vec::new();

    let (use_cross, cargo_bin, no_default_features, cargo_args, node_profile, node_args) = if role
        .includes_node()
    {
        let is_cross = rust_target != host_target;
        let use_cross = overrides.use_cross.unwrap_or(is_cross);
        let cargo_bin = if use_cross { "cross" } else { "cargo" }.to_owned();

        let webtransport_requested = overrides
            .features
            .iter()
            .any(|f| f.trim() == "webtransport");

        let no_default_features = match overrides.no_default_features {
            Some(explicit) => explicit,
            None => {
                if constrained_ram && !webtransport_requested {
                    notes.push(format!(
                            "RAM <= 1024 MB ({} MB): disabling default `webtransport` feature via --no-default-features",
                            spec.ram_mb
                        ));
                    true
                } else {
                    false
                }
            }
        };

        if use_cross {
            notes.push(format!(
                "Target `{rust_target}` differs from host `{host_target}`: using `cross`"
            ));
        }

        let mut cargo_args = vec![
            "build".to_owned(),
            "-p".to_owned(),
            "ozma-node".to_owned(),
            "--target".to_owned(),
            rust_target.clone(),
        ];
        if overrides.release {
            cargo_args.push("--release".to_owned());
        }
        if no_default_features {
            cargo_args.push("--no-default-features".to_owned());
        }
        if !overrides.features.is_empty() {
            cargo_args.push("--features".to_owned());
            cargo_args.push(overrides.features.join(","));
        }
        cargo_args.extend(overrides.extra_cargo_args.iter().cloned());

        let node_profile = overrides
            .node_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| spec.default_profile.clone());

        let mut node_args = vec!["--profile".to_owned(), node_profile.clone()];
        if spec.bluetooth && !overrides.extra_node_args.iter().any(|a| a == "--bluetooth") {
            node_args.push("--bluetooth".to_owned());
        }
        if spec.usb_otg_udc
            && !overrides
                .extra_node_args
                .iter()
                .any(|a| a == "--usb-gadget")
        {
            node_args.push("--usb-gadget".to_owned());
        }
        node_args.extend(overrides.extra_node_args.iter().cloned());

        (
            use_cross,
            cargo_bin,
            no_default_features,
            cargo_args,
            node_profile,
            node_args,
        )
    } else {
        (
            false,
            "cargo".to_owned(),
            false,
            Vec::new(),
            spec.default_profile.clone(),
            Vec::new(),
        )
    };

    let controller_commands = if role.includes_controller() {
        if !spec
            .effective_supported_roles()
            .contains(&DeployRole::Controller)
        {
            notes.push(format!(
                "Board `{}` primary role is node ({} MB RAM): running controller may require swap or an external host",
                spec.id, spec.ram_mb
            ));
        }
        vec![
            format!("docker pull --platform {docker_platform} ghcr.io/ozmalabs/ozma-controller:latest"),
            format!("docker run -d --name ozma-controller --restart unless-stopped --platform {docker_platform} -p 8000:8000 ghcr.io/ozmalabs/ozma-controller:latest"),
            "python3 -m pip install ./controller".to_owned(),
            "uvicorn controller.api:app --host 0.0.0.0 --port 8000".to_owned(),
        ]
    } else {
        Vec::new()
    };

    BuildPlan {
        board_id: spec.id.clone(),
        board_name: spec.name.clone(),
        role,
        rust_target,
        docker_platform,
        cargo_bin,
        use_cross,
        release: overrides.release,
        no_default_features,
        features: overrides.features.clone(),
        cargo_args,
        node_profile,
        node_args,
        controller_commands,
        constrained_ram,
        notes,
    }
}

impl BuildPlan {
    /// Serializes the build plan as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Formats a human-readable summary of the build plan.
    pub fn to_summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Board:       {} ({})\n",
            self.board_name, self.board_id
        ));
        out.push_str(&format!("Role:        {}\n", self.role));
        out.push_str(&format!("Target:      {}\n", self.rust_target));
        out.push_str(&format!("Platform:    {}\n", self.docker_platform));
        out.push_str(&format!("Constrained: {}\n", self.constrained_ram));
        if !self.cargo_args.is_empty() {
            out.push_str(&format!("Toolchain:   {}\n", self.cargo_bin));
            out.push_str(&format!(
                "Build cmd:   {} {}\n",
                self.cargo_bin,
                join_shell_args(&self.cargo_args)
            ));
        }
        if !self.node_args.is_empty() {
            out.push_str(&format!(
                "Node cmd:    ozma-node {}\n",
                join_shell_args(&self.node_args)
            ));
        }
        if !self.controller_commands.is_empty() {
            out.push_str("Controller:\n");
            for cmd in &self.controller_commands {
                out.push_str(&format!("  {cmd}\n"));
            }
        }
        if !self.notes.is_empty() {
            out.push_str("Notes:\n");
            for note in &self.notes {
                out.push_str(&format!("  - {note}\n"));
            }
        }
        out
    }

    /// Formats an executable POSIX/bash script that builds `ozma-node` and/or deploys `ozma-controller`.
    pub fn to_shell_script(&self) -> String {
        let mut out = String::new();
        out.push_str("#!/usr/bin/env bash\n");
        out.push_str("set -euo pipefail\n\n");
        out.push_str(&format!(
            "# Board: {} ({})\n",
            self.board_name, self.board_id
        ));
        out.push_str(&format!("# Role: {}\n", self.role));
        out.push_str(&format!("# Target: {}\n", self.rust_target));
        out.push_str(&format!("# Platform: {}\n", self.docker_platform));
        for note in &self.notes {
            out.push_str(&format!("# Note: {note}\n"));
        }
        out.push('\n');

        if self.role.includes_node() && !self.cargo_args.is_empty() {
            let profile_dir = if self.release { "release" } else { "debug" };
            let bin_path = format!("target/{}/{}/ozma-node", self.rust_target, profile_dir);
            let build_cmd = format!("{} {}", self.cargo_bin, join_shell_args(&self.cargo_args));
            let node_cmd = format!("ozma-node {}", join_shell_args(&self.node_args));

            out.push_str(&format!("{build_cmd}\n\n"));
            out.push_str(&format!(
                "echo \"Built {bin_path}\"\necho \"Run on target: {node_cmd}\"\n"
            ));
        }

        if self.role.includes_controller() && !self.controller_commands.is_empty() {
            if self.role.includes_node() {
                out.push('\n');
            }
            out.push_str(&format!(
                "# Controller deployment ({})\n",
                self.docker_platform
            ));
            for (idx, cmd) in self.controller_commands.iter().enumerate() {
                if idx < 2 {
                    out.push_str(&format!("{cmd}\n"));
                } else {
                    out.push_str(&format!("# Source install alternative: {cmd}\n"));
                }
            }
        }

        out
    }
}

fn join_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=,:".contains(c))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }
}
