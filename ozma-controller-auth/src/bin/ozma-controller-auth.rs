// SPDX-License-Identifier: AGPL-3.0-only
//! Command-line access to the C1 formats, for compatibility checks against
//! the Python controller (see `gate/compat.py`). Reads and writes only the
//! paths given on the command line.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ozma_controller_auth::{audit, jwt, origin, password};
use ozma_controller_keystore::{JwtKeyRing, KeyPaths};

#[derive(Parser)]
#[command(name = "ozma-controller-auth")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Verify an audit log file; prints verify_chain's fields as JSON.
    AuditVerify {
        file: PathBuf,
        #[arg(long)]
        key_file: Option<PathBuf>,
    },
    /// Append one entry to today's audit file in DIR.
    AuditAppend {
        dir: PathBuf,
        #[arg(long = "type")]
        event_type: String,
        #[arg(long)]
        source: String,
        #[arg(long, default_value = "{}")]
        data: String,
        #[arg(long, default_value = "info")]
        severity: String,
        #[arg(long)]
        key_file: Option<PathBuf>,
    },
    /// Issue a JWT with the key in STATE_DIR (controller-jwt.key, controller-master.key).
    JwtIssue {
        #[arg(long)]
        state_dir: PathBuf,
        #[arg(long)]
        sub: String,
        #[arg(long, value_delimiter = ',')]
        scopes: Vec<String>,
        #[arg(long, default_value_t = 86_400)]
        expiry: i64,
        /// Issue as the core does (`kid` header, `jti` claim).
        #[arg(long)]
        core: bool,
    },
    /// Verify a JWT with the key in STATE_DIR; prints the claims.
    JwtVerify {
        #[arg(long)]
        state_dir: PathBuf,
        token: String,
    },
    /// Print the JWKS of the key in STATE_DIR.
    Jwks {
        #[arg(long)]
        state_dir: PathBuf,
    },
    /// Hash a password into a PHC record.
    HashPassword { password: String },
    /// Exit 0 when PASSWORD matches RECORD.
    VerifyPassword { password: String, record: String },
    /// Print the HTTPS origin VALUE normalises to (exit 1 when refused).
    Origin { value: String },
}

/// The JWT key ring of STATE_DIR (`controller-jwt.key`, `controller-master.key`).
fn ring(state_dir: &std::path::Path) -> Result<JwtKeyRing, String> {
    JwtKeyRing::open(&KeyPaths::in_dir(state_dir)).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let key = |p: &Option<PathBuf>| -> Result<Option<Vec<u8>>, String> {
        p.as_ref().map(|k| audit::load_hmac_key(k).map_err(|e| e.to_string())).transpose()
    };
    let result: Result<bool, String> = (|| match cli.cmd {
        Cmd::AuditVerify { file, key_file } => {
            let v = audit::verify_file(&file, key(&key_file)?.as_deref());
            println!("{}", serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?);
            Ok(v.ok)
        }
        Cmd::AuditAppend { dir, event_type, source, data, severity, key_file } => {
            let data: serde_json::Value = serde_json::from_str(&data).map_err(|e| e.to_string())?;
            let mut log = audit::AuditLog::new(dir, key(&key_file)?);
            let hash = log.append(&event_type, &source, data, &severity).map_err(|e| e.to_string())?;
            println!("{hash}");
            Ok(true)
        }
        Cmd::JwtIssue { state_dir, sub, scopes, expiry, core } => {
            let k = ring(&state_dir)?;
            let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
            let now = jwt::now_secs() as i64;
            if core {
                println!("{}", jwt::create_core(&k, &scopes, expiry, &sub, now));
            } else {
                println!("{}", jwt::create(&k, &scopes, expiry, &sub, None, None, now));
            }
            Ok(true)
        }
        Cmd::JwtVerify { state_dir, token } => {
            let k = ring(&state_dir)?;
            match jwt::verify_ring(&token, &k, None, None, jwt::now_secs()) {
                Some(c) => {
                    println!("{}", serde_json::Value::Object(c.raw));
                    Ok(true)
                }
                None => Ok(false),
            }
        }
        Cmd::Jwks { state_dir } => {
            println!("{}", ring(&state_dir)?.jwks(jwt::now_secs() as i64));
            Ok(true)
        }
        Cmd::HashPassword { password: p } => {
            println!("{}", password::hash_password(&p));
            Ok(true)
        }
        Cmd::VerifyPassword { password: p, record } => Ok(password::verify_password(&p, &record)),
        Cmd::Origin { value } => match origin::parse_https_origin(&value) {
            Ok(o) => {
                println!("{o}");
                Ok(true)
            }
            Err(e) => {
                println!("{e}");
                Ok(false)
            }
        },
    })();
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("ozma-controller-auth: {e}");
            ExitCode::from(2)
        }
    }
}
