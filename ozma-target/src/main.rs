#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use ozma_target::{
    builtin_profiles, detect_hardware, detect_hardware_with_root, find_profile,
    kernel_module_manifest, load_spec_file, plan_build, plan_flash, write_spec_template,
    BuildOverrides, DeployRole, HardwareSpec, TargetError,
};

#[derive(Debug, Parser)]
#[command(
    name = "ozma-target",
    version,
    about = "Hardware-aware Rust build target and ozma-node profile selector"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// List built-in board and target profiles.
    List {
        /// Emit profiles as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Detect local hardware capabilities from sysfs/procfs.
    Detect {
        /// Override filesystem root used for /proc and /sys probes.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Emit detected hardware spec as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Report repository-evidenced kernel module requirements for a built-in target.
    Modules {
        /// Built-in target ID (for example `nanokvm-riscv64`).
        #[arg(long)]
        board: String,
    },
    /// Generate a Cargo build and ozma-node runtime plan.
    Plan(PlanArgs),
    /// Generate a safe dry-run image build and block-device flash plan.
    Flash(FlashArgs),
    /// Write a customizable hardware.json template.
    Init {
        /// Output path for the generated JSON template.
        #[arg(long, short, default_value = "hardware.json")]
        output: PathBuf,
        /// Seed the template from a built-in board ID instead of auto-detecting.
        #[arg(long)]
        board: Option<String>,
        /// Overwrite the output file if it already exists.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Args)]
struct PlanArgs {
    /// Use a built-in board ID (e.g. `milkv-duo-s-512m`).
    #[arg(long, conflicts_with_all = ["detect", "spec"])]
    board: Option<String>,
    /// Auto-detect hardware from the local machine (default when no source flag is passed).
    #[arg(long, conflicts_with_all = ["board", "spec"])]
    detect: bool,
    /// Load a custom HardwareSpec JSON file.
    #[arg(long, conflicts_with_all = ["board", "detect"])]
    spec: Option<PathBuf>,
    /// Override filesystem root when using --detect.
    #[arg(long)]
    root: Option<PathBuf>,

    /// Deployment role (`node`, `controller`, or `both`).
    #[arg(long, value_enum, default_value_t = DeployRole::Node)]
    role: DeployRole,
    /// Override the Cargo --target triple.
    #[arg(long)]
    target: Option<String>,
    /// Additional Cargo --features to pass to ozma-node (comma-separated or repeatable).
    #[arg(long, value_delimiter = ',')]
    features: Vec<String>,
    /// Force --no-default-features.
    #[arg(long, conflicts_with = "with_default_features")]
    no_default_features: bool,
    /// Keep default features even on constrained-RAM boards.
    #[arg(long, conflicts_with = "no_default_features")]
    with_default_features: bool,
    /// Force using `cross` instead of `cargo`.
    #[arg(long, conflicts_with = "no_cross")]
    cross: bool,
    /// Force using `cargo` instead of `cross`.
    #[arg(long, conflicts_with = "cross")]
    no_cross: bool,
    /// Build without `--release`.
    #[arg(long)]
    debug: bool,
    /// Extra arguments appended to the Cargo build command.
    #[arg(long = "cargo-arg")]
    cargo_args: Vec<String>,
    /// Override `ozma-node --profile` (`hardware`, `vm`, or `desktop`).
    #[arg(long)]
    profile: Option<String>,
    /// Extra arguments appended to the `ozma-node` runtime command.
    #[arg(long = "node-arg")]
    node_args: Vec<String>,

    /// Emit the build plan as JSON.
    #[arg(long, conflicts_with = "shell")]
    json: bool,
    /// Emit an executable bash build script.
    #[arg(long, conflicts_with = "json")]
    shell: bool,
}

#[derive(Debug, Args)]
struct FlashArgs {
    /// Use a built-in board or appliance ID (e.g. `nanokvm-riscv64`).
    #[arg(long, conflicts_with_all = ["detect", "spec"])]
    board: Option<String>,
    /// Auto-detect hardware from the local machine (default when no source flag is passed).
    #[arg(long, conflicts_with_all = ["board", "spec"])]
    detect: bool,
    /// Load a custom HardwareSpec JSON file.
    #[arg(long, conflicts_with_all = ["board", "detect"])]
    spec: Option<PathBuf>,
    /// Override filesystem root when using --detect.
    #[arg(long)]
    root: Option<PathBuf>,

    /// Target block device path for dd dry-run planning (e.g. `/dev/mmcblk0` or `/dev/sdb`).
    #[arg(long)]
    device: String,
    /// Output image path (defaults to `images/ozma-node-<arch>.img`).
    #[arg(long)]
    image_out: Option<PathBuf>,

    /// Emit the flash plan as JSON.
    #[arg(long, conflicts_with = "shell")]
    json: bool,
    /// Emit a bash flash script (dry-run output; never writes to block devices).
    #[arg(long, conflicts_with = "json")]
    shell: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    run(cli)
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::List { json } => {
            let profiles = builtin_profiles();
            if json {
                println!("{}", serde_json::to_string_pretty(&profiles)?);
            } else {
                for spec in profiles {
                    println!(
                        "{:<20} {:<28} {:>5} MB  profile={:<8} {}",
                        spec.id,
                        spec.effective_rust_target(),
                        spec.ram_mb,
                        spec.default_profile,
                        spec.name
                    );
                }
            }
        }
        Commands::Detect { root, json } => {
            let spec = match root {
                Some(path) => detect_hardware_with_root(&path),
                None => detect_hardware(),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&spec)?);
            } else {
                print_hardware_summary(&spec);
            }
        }
        Commands::Modules { board } => {
            let spec = find_profile(&board).ok_or(TargetError::UnknownBoard(board))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&kernel_module_manifest(&spec))?
            );
        }
        Commands::Plan(args) => {
            let spec = resolve_spec_source(
                args.board.as_deref(),
                args.spec.as_deref(),
                args.root.as_deref(),
            )?;
            let overrides = build_overrides(&args);
            let plan = plan_build(&spec, &overrides);
            if args.json {
                println!("{}", plan.to_json_pretty()?);
            } else if args.shell {
                print!("{}", plan.to_shell_script());
            } else {
                print!("{}", plan.to_summary());
            }
        }
        Commands::Flash(args) => {
            let spec = resolve_spec_source(
                args.board.as_deref(),
                args.spec.as_deref(),
                args.root.as_deref(),
            )?;
            let plan = plan_flash(&spec, &args.device, args.image_out.as_deref())?;
            if args.json {
                println!("{}", plan.to_json_pretty()?);
            } else if args.shell {
                print!("{}", plan.to_shell_script());
            } else {
                print!("{}", plan.to_summary());
            }
        }
        Commands::Init {
            output,
            board,
            force,
        } => {
            let spec = match board {
                Some(id) => find_profile(&id).ok_or(TargetError::UnknownBoard(id))?,
                None => detect_hardware(),
            };
            write_spec_template(&output, &spec, force)?;
            println!("Wrote {} (seeded from `{}`)", output.display(), spec.id);
        }
    }
    Ok(())
}

fn resolve_spec_source(
    board: Option<&str>,
    spec_path: Option<&Path>,
    root: Option<&Path>,
) -> Result<HardwareSpec> {
    if let Some(id) = board {
        return find_profile(id)
            .ok_or_else(|| TargetError::UnknownBoard(id.to_owned()))
            .context("failed to resolve --board");
    }
    if let Some(path) = spec_path {
        return load_spec_file(path).context("failed to load --spec");
    }
    let spec = match root {
        Some(root) => detect_hardware_with_root(root),
        None => detect_hardware(),
    };
    Ok(spec)
}

fn build_overrides(args: &PlanArgs) -> BuildOverrides {
    let no_default_features = if args.no_default_features {
        Some(true)
    } else if args.with_default_features {
        Some(false)
    } else {
        None
    };

    let use_cross = if args.cross {
        Some(true)
    } else if args.no_cross {
        Some(false)
    } else {
        None
    };

    BuildOverrides {
        role: args.role,
        rust_target: args.target.clone(),
        use_cross,
        release: !args.debug,
        no_default_features,
        features: args.features.clone(),
        extra_cargo_args: args.cargo_args.clone(),
        node_profile: args.profile.clone(),
        extra_node_args: args.node_args.clone(),
    }
}

fn print_hardware_summary(spec: &HardwareSpec) {
    println!("ID:            {}", spec.id);
    println!("Name:          {}", spec.name);
    println!("Arch / OS:     {} / {}", spec.arch, spec.os);
    println!("RAM:           {} MB", spec.ram_mb);
    println!("Rust target:   {}", spec.effective_rust_target());
    println!("Node profile:  {}", spec.default_profile);
    println!(
        "Peripherals:   wifi={}, bluetooth={}, usb_otg_udc={}, video_capture={}, desktop_gpu={}",
        spec.wifi, spec.bluetooth, spec.usb_otg_udc, spec.video_capture, spec.desktop_gpu
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_list_subcommand() {
        let cli = Cli::try_parse_from(["ozma-target", "list", "--json"]).expect("parse list");
        assert!(matches!(cli.command, Commands::List { json: true }));
    }

    #[test]
    fn parse_detect_subcommand() {
        let cli = Cli::try_parse_from(["ozma-target", "detect", "--root", "/tmp/sys", "--json"])
            .expect("parse detect");
        match cli.command {
            Commands::Detect { root, json } => {
                assert_eq!(root, Some(PathBuf::from("/tmp/sys")));
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parse_modules_subcommand() {
        let cli = Cli::try_parse_from(["ozma-target", "modules", "--board", "nanokvm-riscv64"])
            .expect("parse modules");
        assert!(matches!(cli.command, Commands::Modules { board } if board == "nanokvm-riscv64"));
    }

    #[test]
    fn parse_plan_with_board_and_overrides() {
        let cli = Cli::try_parse_from([
            "ozma-target",
            "plan",
            "--board",
            "milkv-duo-s-512m",
            "--target",
            "riscv64gc-unknown-linux-musl",
            "--features",
            "webtransport,stub-gadget",
            "--cross",
            "--shell",
        ])
        .expect("parse plan");

        match cli.command {
            Commands::Plan(args) => {
                assert_eq!(args.board.as_deref(), Some("milkv-duo-s-512m"));
                assert_eq!(args.target.as_deref(), Some("riscv64gc-unknown-linux-musl"));
                assert_eq!(args.features, vec!["webtransport", "stub-gadget"]);
                assert!(args.cross);
                assert!(args.shell);
                let overrides = build_overrides(&args);
                assert_eq!(overrides.use_cross, Some(true));
                assert!(overrides.release);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parse_plan_rejects_conflicting_sources() {
        let err = Cli::try_parse_from([
            "ozma-target",
            "plan",
            "--board",
            "milkv-duo-s-512m",
            "--detect",
        ])
        .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn parse_plan_with_role_controller_and_both() {
        let cli_ctrl = Cli::try_parse_from([
            "ozma-target",
            "plan",
            "--board",
            "rpi4-arm64",
            "--role",
            "controller",
        ])
        .expect("parse plan controller");
        match cli_ctrl.command {
            Commands::Plan(args) => {
                assert_eq!(args.role, DeployRole::Controller);
                assert_eq!(build_overrides(&args).role, DeployRole::Controller);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cli_both = Cli::try_parse_from([
            "ozma-target",
            "plan",
            "--board",
            "rpi5-arm64",
            "--role",
            "both",
        ])
        .expect("parse plan both");
        match cli_both.command {
            Commands::Plan(args) => {
                assert_eq!(args.role, DeployRole::Both);
                assert_eq!(build_overrides(&args).role, DeployRole::Both);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parse_init_subcommand() {
        let cli = Cli::try_parse_from([
            "ozma-target",
            "init",
            "--board",
            "milkv-duo-s-512m",
            "--output",
            "custom.json",
            "--force",
        ])
        .expect("parse init");

        match cli.command {
            Commands::Init {
                output,
                board,
                force,
            } => {
                assert_eq!(output, PathBuf::from("custom.json"));
                assert_eq!(board.as_deref(), Some("milkv-duo-s-512m"));
                assert!(force);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parse_flash_subcommand() {
        let cli = Cli::try_parse_from([
            "ozma-target",
            "flash",
            "--board",
            "nanokvm-riscv64",
            "--device",
            "/dev/mmcblk0",
            "--image-out",
            "images/custom.img",
            "--json",
        ])
        .expect("parse flash");

        match cli.command {
            Commands::Flash(args) => {
                assert_eq!(args.board.as_deref(), Some("nanokvm-riscv64"));
                assert_eq!(args.device, "/dev/mmcblk0");
                assert_eq!(args.image_out, Some(PathBuf::from("images/custom.img")));
                assert!(args.json);
                assert!(!args.shell);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
