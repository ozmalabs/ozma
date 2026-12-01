// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Desktop audio sink provisioning for `ozma-node --profile desktop`.
//!
//! Creates (or reuses) a per-seat `module-null-sink` named
//! `ozma-desktop-<seat>` (and optionally a `module-remap-source` over its
//! `<sink>.monitor`) via an injectable [`CommandRunner`] (`pactl` argv-only,
//! never a shell). Created module IDs are tracked so [`DesktopAudioProvisioner::teardown`]
//! unloads only the modules this provisioner created, leaving any pre-existing
//! sink or source untouched.
//!
//! When `pactl` is missing or returns an error, provisioning never fabricates
//! success and always returns a typed [`DesktopAudioProvisionError`].

use std::sync::{Arc, Mutex};

use ozma_audio::{
    AudioError, AudioTarget, CommandRunner, TokioCommandRunner, DEFAULT_SINK_CHANNELS,
    DEFAULT_SINK_RATE, DEFAULT_SOURCE_CHANNELS, MAX_SINK_CHANNELS, MAX_SINK_RATE,
    MAX_SOURCE_CHANNELS, MIN_SINK_RATE, NULL_SINK_MODULE, PACTL, REMAP_SOURCE_MODULE,
};
use thiserror::Error;
use tracing::{debug, info, warn};

/// Default sink name prefix for desktop seats: `ozma-desktop-<seat>`.
pub const DEFAULT_DESKTOP_SINK_PREFIX: &str = "ozma-desktop-";

/// Default `device.description` prefix for desktop sinks.
pub const DEFAULT_DESKTOP_DESCRIPTION_PREFIX: &str = "Ozma-Desktop-";

/// Default suffix appended to the sink name when creating an optional remap source.
pub const DEFAULT_REMAP_SOURCE_SUFFIX: &str = "-mic";

/// Configuration for [`DesktopAudioProvisioner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopAudioConfig {
    /// Seat identifier (for example `seat0` or `default`).
    pub seat: String,
    /// Prefix for the null sink name. Full sink name is `<sink_prefix><seat>`.
    pub sink_prefix: String,
    /// Prefix for `device.description` (must be a single token without spaces).
    pub description_prefix: String,
    /// Sample rate in Hz for newly created null sinks.
    pub rate: u32,
    /// Channel count for newly created null sinks.
    pub channels: u16,
    /// Whether to also provision a `module-remap-source` over `<sink>.monitor`.
    pub create_remap_source: bool,
    /// Optional explicit name for the remap source. When `None` and
    /// `create_remap_source` is `true`, `<sink_name>-mic` is used.
    pub remap_source_name: Option<String>,
    /// Channel count for newly created remap sources.
    pub remap_source_channels: u16,
}

impl DesktopAudioConfig {
    /// Build a validated-by-default config for `seat` (48 kHz stereo, no remap source).
    pub fn new(seat: impl Into<String>) -> Self {
        Self {
            seat: seat.into(),
            sink_prefix: DEFAULT_DESKTOP_SINK_PREFIX.to_owned(),
            description_prefix: DEFAULT_DESKTOP_DESCRIPTION_PREFIX.to_owned(),
            rate: DEFAULT_SINK_RATE,
            channels: DEFAULT_SINK_CHANNELS,
            create_remap_source: false,
            remap_source_name: None,
            remap_source_channels: DEFAULT_SOURCE_CHANNELS,
        }
    }

    /// Enable or disable provisioning an accompanying `module-remap-source`.
    pub fn with_remap_source(mut self, enabled: bool) -> Self {
        self.create_remap_source = enabled;
        self
    }

    /// Set an explicit name for the optional `module-remap-source` (implies `create_remap_source = true`).
    pub fn with_remap_source_name(mut self, name: impl Into<String>) -> Self {
        self.create_remap_source = true;
        self.remap_source_name = Some(name.into());
        self
    }

    /// Full null sink name: `<sink_prefix><seat>`.
    pub fn sink_name(&self) -> String {
        format!("{}{}", self.sink_prefix, self.seat)
    }

    /// Full `device.description` token for the null sink.
    pub fn sink_description(&self) -> String {
        format!("{}{}", self.description_prefix, self.seat)
    }

    /// Remap source name when `create_remap_source` is enabled.
    pub fn source_name(&self) -> Option<String> {
        if !self.create_remap_source {
            return None;
        }
        Some(
            self.remap_source_name
                .clone()
                .unwrap_or_else(|| format!("{}{}", self.sink_name(), DEFAULT_REMAP_SOURCE_SUFFIX)),
        )
    }

    /// Validate all fields before invoking `pactl`.
    pub fn validate(&self) -> Result<(), DesktopAudioProvisionError> {
        validate_token("seat", &self.seat)?;
        validate_token("sink_prefix", &self.sink_prefix)?;
        validate_token("description_prefix", &self.description_prefix)?;

        let sink_name = self.sink_name();
        validate_token("sink_name", &sink_name)?;
        validate_token("sink_description", &self.sink_description())?;

        if self.channels == 0 || self.channels > MAX_SINK_CHANNELS {
            return Err(DesktopAudioProvisionError::InvalidConfig {
                detail: format!(
                    "sink channels must be between 1 and {MAX_SINK_CHANNELS}, got {}",
                    self.channels
                ),
            });
        }
        if !(MIN_SINK_RATE..=MAX_SINK_RATE).contains(&self.rate) {
            return Err(DesktopAudioProvisionError::InvalidConfig {
                detail: format!(
                    "sink rate must be between {MIN_SINK_RATE} and {MAX_SINK_RATE} Hz, got {}",
                    self.rate
                ),
            });
        }
        if let Some(source_name) = self.source_name() {
            validate_token("remap_source_name", &source_name)?;
            if self.remap_source_channels == 0 || self.remap_source_channels > MAX_SOURCE_CHANNELS {
                return Err(DesktopAudioProvisionError::InvalidConfig {
                    detail: format!(
                        "remap source channels must be between 1 and {MAX_SOURCE_CHANNELS}, got {}",
                        self.remap_source_channels
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Typed failure returned by [`DesktopAudioProvisioner`].
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DesktopAudioProvisionError {
    /// Configuration or seat name is invalid.
    #[error("invalid desktop audio provisioning configuration: {detail}")]
    InvalidConfig { detail: String },

    /// `pactl` is not installed or could not be found on `PATH`.
    #[error("required audio control binary `{command}` is missing: {remediation}")]
    MissingPactl {
        command: String,
        remediation: String,
    },

    /// `pactl` exited with a non-zero status.
    #[error("`{command}` failed (exit {status}): {stderr}")]
    CommandFailed {
        command: String,
        status: i32,
        stderr: String,
    },

    /// `pactl` succeeded but produced output that could not be parsed.
    #[error("could not parse output from `{command}`: {reason} (output: {output:?})")]
    OutputParse {
        command: String,
        output: String,
        reason: String,
    },

    /// Process spawn/IO failure when running `pactl`.
    #[error("failed to execute `{command}`: {message}")]
    Process { command: String, message: String },

    /// One or more module unloads failed during [`DesktopAudioProvisioner::teardown`].
    #[error("desktop audio teardown failed: {}", failures.join("; "))]
    TeardownFailed { failures: Vec<String> },
}

/// Result of provisioning a desktop seat's audio sink (and optional remap source).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvisionedDesktopAudio {
    /// Name of the null sink (for example `ozma-desktop-seat0`).
    pub sink_name: String,
    /// Monitor capture target (`<sink_name>.monitor`).
    pub monitor_target: String,
    /// Typed [`AudioTarget::SinkMonitor`] ready for [`crate::audio_runtime::configure_target`].
    pub audio_target: AudioTarget,
    /// `true` if this call loaded a new `module-null-sink`; `false` if an existing sink was reused.
    pub sink_created: bool,
    /// Module ID returned by `pactl load-module module-null-sink` when `sink_created` is `true`.
    pub sink_module_id: Option<u32>,
    /// Name of the remap source if `create_remap_source` was enabled.
    pub remap_source_name: Option<String>,
    /// `true` if this call loaded a new `module-remap-source`; `false` if reused or not requested.
    pub remap_source_created: bool,
    /// Module ID returned by `pactl load-module module-remap-source` when `remap_source_created` is `true`.
    pub remap_source_module_id: Option<u32>,
}

/// Provisions and tears down an `ozma-desktop-<seat>` null sink (and optional
/// `module-remap-source`) via an injectable [`CommandRunner`].
pub struct DesktopAudioProvisioner {
    config: DesktopAudioConfig,
    runner: Arc<dyn CommandRunner>,
    created_modules: Mutex<Vec<u32>>,
}

impl DesktopAudioProvisioner {
    /// Create a provisioner backed by a custom [`CommandRunner`] (for tests or shared runners).
    pub fn new(config: DesktopAudioConfig, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            config,
            runner,
            created_modules: Mutex::new(Vec::new()),
        }
    }

    /// Create a provisioner backed by [`TokioCommandRunner`].
    pub fn system(config: DesktopAudioConfig) -> Self {
        Self::new(config, Arc::new(TokioCommandRunner::new()))
    }

    /// Provisioning configuration.
    pub fn config(&self) -> &DesktopAudioConfig {
        &self.config
    }

    /// Module IDs currently tracked as created by this provisioner.
    pub fn created_module_ids(&self) -> Vec<u32> {
        self.created_modules.lock().unwrap().clone()
    }

    /// Ensure the `ozma-desktop-<seat>` null sink (and optional remap source)
    /// exists. Reuses an existing sink/source without loading duplicate modules.
    pub async fn provision(&self) -> Result<ProvisionedDesktopAudio, DesktopAudioProvisionError> {
        self.config.validate()?;

        let sink_name = self.config.sink_name();
        let monitor_target = AudioTarget::monitor_name(&sink_name);
        let audio_target = AudioTarget::SinkMonitor(sink_name.clone());

        let (sink_created, sink_module_id) = if self.sink_exists(&sink_name).await? {
            debug!(sink = %sink_name, "reusing existing desktop audio sink");
            (false, None)
        } else {
            let argv = vec![
                PACTL.to_owned(),
                "load-module".to_owned(),
                NULL_SINK_MODULE.to_owned(),
                format!("sink_name={sink_name}"),
                format!(
                    "sink_properties=device.description={}",
                    self.config.sink_description()
                ),
                format!("rate={}", self.config.rate),
                format!("channels={}", self.config.channels),
            ];
            let stdout = self.run_pactl(&argv).await?;
            let module_id = parse_module_id(&stdout, &argv)?;
            self.record_module(module_id);
            info!(sink = %sink_name, module_id, "provisioned desktop audio null sink");
            (true, Some(module_id))
        };

        let (remap_source_name, remap_source_created, remap_source_module_id) = if let Some(
            source_name,
        ) =
            self.config.source_name()
        {
            match self
                .ensure_remap_source(&source_name, &monitor_target)
                .await
            {
                Ok((created, module_id)) => (Some(source_name), created, module_id),
                Err(error) => {
                    if let Some(id) = sink_module_id {
                        if let Err(rollback_err) = self.unload_module(id).await {
                            warn!(
                                module_id = id,
                                error = %rollback_err,
                                "failed to roll back newly created desktop sink after remap source error"
                            );
                        } else {
                            self.remove_recorded_module(id);
                        }
                    }
                    return Err(error);
                }
            }
        } else {
            (None, false, None)
        };

        Ok(ProvisionedDesktopAudio {
            sink_name,
            monitor_target,
            audio_target,
            sink_created,
            sink_module_id,
            remap_source_name,
            remap_source_created,
            remap_source_module_id,
        })
    }

    /// Unload all modules created by this provisioner in reverse creation order.
    ///
    /// Pre-existing sinks/sources that were reused are never unloaded. Calling
    /// `teardown()` when no modules were created (or after a successful
    /// teardown) is a no-op returning `Ok(Vec::new())`.
    pub async fn teardown(&self) -> Result<Vec<u32>, DesktopAudioProvisionError> {
        let module_ids = {
            let mut guard = self.created_modules.lock().unwrap();
            let drained: Vec<u32> = guard.drain(..).rev().collect();
            drained
        };

        if module_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut unloaded = Vec::with_capacity(module_ids.len());
        let mut errors: Vec<(u32, DesktopAudioProvisionError)> = Vec::new();

        for module_id in module_ids {
            match self.unload_module(module_id).await {
                Ok(()) => {
                    info!(module_id, "unloaded desktop audio module");
                    unloaded.push(module_id);
                }
                Err(err) => {
                    warn!(module_id, error = %err, "failed to unload desktop audio module");
                    errors.push((module_id, err));
                }
            }
        }

        if errors.is_empty() {
            return Ok(unloaded);
        }

        // Re-record module IDs that failed to unload (in original creation order)
        // so a subsequent teardown attempt can retry them.
        {
            let mut guard = self.created_modules.lock().unwrap();
            for (module_id, _) in errors.iter().rev() {
                if !guard.contains(module_id) {
                    guard.push(*module_id);
                }
            }
        }

        if errors.len() == 1 {
            return Err(errors.into_iter().next().unwrap().1);
        }

        Err(DesktopAudioProvisionError::TeardownFailed {
            failures: errors
                .into_iter()
                .map(|(id, err)| format!("module {id}: {err}"))
                .collect(),
        })
    }

    async fn ensure_remap_source(
        &self,
        source_name: &str,
        monitor_target: &str,
    ) -> Result<(bool, Option<u32>), DesktopAudioProvisionError> {
        if self.source_exists(source_name).await? {
            debug!(source = %source_name, "reusing existing desktop remap source");
            return Ok((false, None));
        }

        let description = format!("{}-mic", self.config.sink_description());
        let argv = vec![
            PACTL.to_owned(),
            "load-module".to_owned(),
            REMAP_SOURCE_MODULE.to_owned(),
            format!("master={monitor_target}"),
            format!("source_name={source_name}"),
            format!("source_properties=device.description={description}"),
            format!("channels={}", self.config.remap_source_channels),
        ];
        let stdout = self.run_pactl(&argv).await?;
        let module_id = parse_module_id(&stdout, &argv)?;
        self.record_module(module_id);
        info!(
            source = %source_name,
            master = %monitor_target,
            module_id,
            "provisioned desktop audio remap source"
        );
        Ok((true, Some(module_id)))
    }

    async fn sink_exists(&self, sink_name: &str) -> Result<bool, DesktopAudioProvisionError> {
        let argv = short_list_argv("sinks");
        let stdout = self.run_pactl(&argv).await?;
        let exists = parse_short_names(&stdout).any(|candidate| candidate == sink_name);
        Ok(exists)
    }

    async fn source_exists(&self, source_name: &str) -> Result<bool, DesktopAudioProvisionError> {
        let argv = short_list_argv("sources");
        let stdout = self.run_pactl(&argv).await?;
        let exists = parse_short_names(&stdout).any(|candidate| candidate == source_name);
        Ok(exists)
    }

    async fn unload_module(&self, module_id: u32) -> Result<(), DesktopAudioProvisionError> {
        let argv = vec![
            PACTL.to_owned(),
            "unload-module".to_owned(),
            module_id.to_string(),
        ];
        let _ = self.run_pactl(&argv).await?;
        Ok(())
    }

    async fn run_pactl(&self, argv: &[String]) -> Result<String, DesktopAudioProvisionError> {
        let output = self
            .runner
            .run(argv, None)
            .await
            .map_err(|err| map_audio_error(err, argv))?;
        if output.status != 0 {
            return Err(DesktopAudioProvisionError::CommandFailed {
                command: render_command(argv),
                status: output.status,
                stderr: output.stderr.trim().to_owned(),
            });
        }
        Ok(output.stdout)
    }

    fn record_module(&self, module_id: u32) {
        let mut guard = self.created_modules.lock().unwrap();
        if !guard.contains(&module_id) {
            guard.push(module_id);
        }
    }

    fn remove_recorded_module(&self, module_id: u32) {
        let mut guard = self.created_modules.lock().unwrap();
        guard.retain(|id| *id != module_id);
    }
}

fn short_list_argv(kind: &str) -> Vec<String> {
    vec![
        PACTL.to_owned(),
        "list".to_owned(),
        "short".to_owned(),
        kind.to_owned(),
    ]
}

fn parse_short_names(stdout: &str) -> impl Iterator<Item = &str> {
    stdout.lines().filter_map(|line| {
        let mut fields = line.split('\t');
        match (fields.next(), fields.next()) {
            (Some(_), Some(name)) if !name.trim().is_empty() => Some(name.trim()),
            _ => line.split_whitespace().nth(1),
        }
    })
}

fn parse_module_id(stdout: &str, argv: &[String]) -> Result<u32, DesktopAudioProvisionError> {
    stdout
        .trim()
        .parse::<u32>()
        .map_err(|_| DesktopAudioProvisionError::OutputParse {
            command: render_command(argv),
            output: stdout.to_owned(),
            reason: "expected `pactl load-module` to print a numeric module id".to_owned(),
        })
}

fn render_command(argv: &[String]) -> String {
    argv.join(" ")
}

fn map_audio_error(error: AudioError, argv: &[String]) -> DesktopAudioProvisionError {
    match error {
        AudioError::MissingCommand {
            command,
            remediation,
        } => DesktopAudioProvisionError::MissingPactl {
            command,
            remediation,
        },
        AudioError::CommandFailed {
            command,
            status,
            stderr,
        } => DesktopAudioProvisionError::CommandFailed {
            command,
            status,
            stderr,
        },
        AudioError::OutputParse {
            command,
            output,
            reason,
        } => DesktopAudioProvisionError::OutputParse {
            command,
            output,
            reason,
        },
        AudioError::Process { command, message } => {
            DesktopAudioProvisionError::Process { command, message }
        }
        other => DesktopAudioProvisionError::Process {
            command: render_command(argv),
            message: other.to_string(),
        },
    }
}

fn validate_token(field: &str, value: &str) -> Result<(), DesktopAudioProvisionError> {
    if value.is_empty() {
        return Err(DesktopAudioProvisionError::InvalidConfig {
            detail: format!("{field} must not be empty"),
        });
    }
    if value.trim().is_empty() {
        return Err(DesktopAudioProvisionError::InvalidConfig {
            detail: format!("{field} must not be whitespace-only"),
        });
    }
    if let Some(character) = value.chars().find(|character| character.is_control()) {
        return Err(DesktopAudioProvisionError::InvalidConfig {
            detail: format!("{field} must not contain control character {character:?}"),
        });
    }
    if let Some(character) = value.chars().find(|character| {
        !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
    }) {
        return Err(DesktopAudioProvisionError::InvalidConfig {
            detail: format!(
                "{field} must be a single token made of letters, digits, `.`, `_`, or `-`; found {character:?}"
            ),
        });
    }
    if value.starts_with('-') {
        return Err(DesktopAudioProvisionError::InvalidConfig {
            detail: format!("{field} must not start with `-`"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use async_trait::async_trait;
    use ozma_audio::{ChildId, CommandOutput};

    use super::*;

    type ScriptedResponse = Result<CommandOutput, AudioError>;

    struct RecordingRunner {
        calls: Mutex<Vec<Vec<String>>>,
        responses: Mutex<VecDeque<ScriptedResponse>>,
    }

    impl RecordingRunner {
        fn new(responses: Vec<ScriptedResponse>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl CommandRunner for RecordingRunner {
        async fn run(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
        ) -> Result<CommandOutput, AudioError> {
            self.calls.lock().unwrap().push(argv.to_vec());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| {
                    Ok(CommandOutput {
                        status: 0,
                        stdout: String::new(),
                        stderr: String::new(),
                    })
                })
        }

        async fn spawn(&self, _argv: &[String]) -> Result<ChildId, AudioError> {
            unreachable!("DesktopAudioProvisioner does not spawn background processes")
        }

        async fn kill(&self, _child: ChildId) -> Result<(), AudioError> {
            unreachable!("DesktopAudioProvisioner does not spawn background processes")
        }
    }

    fn ok_out(stdout: &str) -> ScriptedResponse {
        Ok(CommandOutput {
            status: 0,
            stdout: stdout.to_owned(),
            stderr: String::new(),
        })
    }

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[tokio::test]
    async fn provision_creates_null_sink_and_teardown_unloads_it() {
        let runner = Arc::new(RecordingRunner::new(vec![
            ok_out("0\talsa_output.pci\tPipeWire\ts16le\tRUNNING\n"),
            ok_out("42\n"),
            ok_out(""),
        ]));
        let provisioner =
            DesktopAudioProvisioner::new(DesktopAudioConfig::new("seat0"), runner.clone());

        let provisioned = provisioner.provision().await.expect("provision sink");
        assert_eq!(provisioned.sink_name, "ozma-desktop-seat0");
        assert_eq!(provisioned.monitor_target, "ozma-desktop-seat0.monitor");
        assert_eq!(
            provisioned.audio_target,
            AudioTarget::SinkMonitor("ozma-desktop-seat0".to_owned())
        );
        assert!(provisioned.sink_created);
        assert_eq!(provisioned.sink_module_id, Some(42));
        assert_eq!(provisioned.remap_source_name, None);
        assert!(!provisioned.remap_source_created);
        assert_eq!(provisioned.remap_source_module_id, None);
        assert_eq!(provisioner.created_module_ids(), vec![42]);

        let unloaded = provisioner.teardown().await.expect("teardown");
        assert_eq!(unloaded, vec![42]);
        assert!(provisioner.created_module_ids().is_empty());

        // Second teardown is a no-op.
        let second = provisioner.teardown().await.expect("second teardown");
        assert!(second.is_empty());

        assert_eq!(
            runner.calls(),
            vec![
                argv(&["pactl", "list", "short", "sinks"]),
                argv(&[
                    "pactl",
                    "load-module",
                    "module-null-sink",
                    "sink_name=ozma-desktop-seat0",
                    "sink_properties=device.description=Ozma-Desktop-seat0",
                    "rate=48000",
                    "channels=2",
                ]),
                argv(&["pactl", "unload-module", "42"]),
            ]
        );
    }

    #[tokio::test]
    async fn provision_with_remap_source_tears_down_in_reverse_order() {
        let runner = Arc::new(RecordingRunner::new(vec![
            ok_out(""),
            ok_out("11\n"),
            ok_out("1\talsa_input.usb\tPipeWire\ts16le\tSUSPENDED\n"),
            ok_out("12\n"),
            ok_out(""),
            ok_out(""),
        ]));
        let provisioner = DesktopAudioProvisioner::new(
            DesktopAudioConfig::new("seat1").with_remap_source(true),
            runner.clone(),
        );

        let provisioned = provisioner
            .provision()
            .await
            .expect("provision sink + remap source");
        assert_eq!(provisioned.sink_name, "ozma-desktop-seat1");
        assert!(provisioned.sink_created);
        assert_eq!(provisioned.sink_module_id, Some(11));
        assert_eq!(
            provisioned.remap_source_name.as_deref(),
            Some("ozma-desktop-seat1-mic")
        );
        assert!(provisioned.remap_source_created);
        assert_eq!(provisioned.remap_source_module_id, Some(12));
        assert_eq!(provisioner.created_module_ids(), vec![11, 12]);

        let unloaded = provisioner.teardown().await.expect("teardown");
        assert_eq!(unloaded, vec![12, 11]);
        assert!(provisioner.created_module_ids().is_empty());

        assert_eq!(
            runner.calls(),
            vec![
                argv(&["pactl", "list", "short", "sinks"]),
                argv(&[
                    "pactl",
                    "load-module",
                    "module-null-sink",
                    "sink_name=ozma-desktop-seat1",
                    "sink_properties=device.description=Ozma-Desktop-seat1",
                    "rate=48000",
                    "channels=2",
                ]),
                argv(&["pactl", "list", "short", "sources"]),
                argv(&[
                    "pactl",
                    "load-module",
                    "module-remap-source",
                    "master=ozma-desktop-seat1.monitor",
                    "source_name=ozma-desktop-seat1-mic",
                    "source_properties=device.description=Ozma-Desktop-seat1-mic",
                    "channels=2",
                ]),
                argv(&["pactl", "unload-module", "12"]),
                argv(&["pactl", "unload-module", "11"]),
            ]
        );
    }

    #[tokio::test]
    async fn provision_reuses_existing_sink_and_teardown_does_not_unload_it() {
        let runner = Arc::new(RecordingRunner::new(vec![ok_out(
            "3\tozma-desktop-seat0\tPipeWire\tfloat32le\tRUNNING\n",
        )]));
        let provisioner =
            DesktopAudioProvisioner::new(DesktopAudioConfig::new("seat0"), runner.clone());

        let provisioned = provisioner.provision().await.expect("reuse existing sink");
        assert_eq!(provisioned.sink_name, "ozma-desktop-seat0");
        assert_eq!(provisioned.monitor_target, "ozma-desktop-seat0.monitor");
        assert!(!provisioned.sink_created);
        assert_eq!(provisioned.sink_module_id, None);
        assert!(provisioner.created_module_ids().is_empty());

        // Teardown must not unload pre-existing modules it did not create.
        let unloaded = provisioner.teardown().await.expect("teardown");
        assert!(unloaded.is_empty());
        assert_eq!(
            runner.calls(),
            vec![argv(&["pactl", "list", "short", "sinks"])]
        );
    }

    #[tokio::test]
    async fn provision_is_idempotent_across_repeated_calls() {
        let runner = Arc::new(RecordingRunner::new(vec![
            ok_out(""),
            ok_out("77\n"),
            ok_out("77\tozma-desktop-default\tPipeWire\tfloat32le\tSUSPENDED\n"),
            ok_out(""),
        ]));
        let provisioner =
            DesktopAudioProvisioner::new(DesktopAudioConfig::new("default"), runner.clone());

        let first = provisioner.provision().await.expect("first provision");
        assert!(first.sink_created);
        assert_eq!(first.sink_module_id, Some(77));

        let second = provisioner.provision().await.expect("second provision");
        assert!(!second.sink_created);
        assert_eq!(second.sink_module_id, None);
        assert_eq!(provisioner.created_module_ids(), vec![77]);

        let unloaded = provisioner.teardown().await.expect("teardown");
        assert_eq!(unloaded, vec![77]);
    }

    #[tokio::test]
    async fn missing_pactl_returns_typed_error_without_fabricating_success() {
        let runner = Arc::new(RecordingRunner::new(vec![Err(
            AudioError::MissingCommand {
                command: "pactl".to_owned(),
                remediation: "install pulseaudio-utils or pipewire-pulse".to_owned(),
            },
        )]));
        let provisioner = DesktopAudioProvisioner::new(DesktopAudioConfig::new("seat0"), runner);

        let error = provisioner
            .provision()
            .await
            .expect_err("missing pactl must fail");
        assert_eq!(
            error,
            DesktopAudioProvisionError::MissingPactl {
                command: "pactl".to_owned(),
                remediation: "install pulseaudio-utils or pipewire-pulse".to_owned(),
            }
        );
        assert!(provisioner.created_module_ids().is_empty());
    }

    #[tokio::test]
    async fn pactl_nonzero_exit_and_bad_module_id_return_typed_errors() {
        let failed_runner = Arc::new(RecordingRunner::new(vec![
            ok_out(""),
            Ok(CommandOutput {
                status: 1,
                stdout: String::new(),
                stderr: "Failure: Module initialization failed".to_owned(),
            }),
        ]));
        let provisioner =
            DesktopAudioProvisioner::new(DesktopAudioConfig::new("seat0"), failed_runner);
        let error = provisioner.provision().await.expect_err("nonzero exit");
        assert!(matches!(
            error,
            DesktopAudioProvisionError::CommandFailed {
                status: 1,
                ref stderr,
                ..
            } if stderr.contains("Module initialization failed")
        ));
        assert!(provisioner.created_module_ids().is_empty());

        let parse_runner = Arc::new(RecordingRunner::new(vec![
            ok_out(""),
            ok_out("not-a-number\n"),
        ]));
        let provisioner =
            DesktopAudioProvisioner::new(DesktopAudioConfig::new("seat0"), parse_runner);
        let error = provisioner
            .provision()
            .await
            .expect_err("unparseable module id");
        assert!(matches!(
            error,
            DesktopAudioProvisionError::OutputParse { ref output, .. } if output == "not-a-number\n"
        ));
        assert!(provisioner.created_module_ids().is_empty());
    }

    #[tokio::test]
    async fn remap_source_failure_rolls_back_newly_created_sink() {
        let runner = Arc::new(RecordingRunner::new(vec![
            ok_out(""),
            ok_out("55\n"),
            ok_out(""),
            Err(AudioError::CommandFailed {
                command: "pactl load-module module-remap-source".to_owned(),
                status: 1,
                stderr: "remap failed".to_owned(),
            }),
            ok_out(""),
        ]));
        let provisioner = DesktopAudioProvisioner::new(
            DesktopAudioConfig::new("seat0").with_remap_source(true),
            runner.clone(),
        );

        let error = provisioner
            .provision()
            .await
            .expect_err("remap failure must propagate");
        assert!(matches!(
            error,
            DesktopAudioProvisionError::CommandFailed { status: 1, .. }
        ));
        assert!(provisioner.created_module_ids().is_empty());
        assert_eq!(
            runner.calls().last(),
            Some(&argv(&["pactl", "unload-module", "55"]))
        );
    }

    #[tokio::test]
    async fn invalid_seat_is_rejected_before_running_commands() {
        let runner = Arc::new(RecordingRunner::new(vec![]));
        let provisioner = DesktopAudioProvisioner::new(
            DesktopAudioConfig::new("seat 0; rm -rf /"),
            runner.clone(),
        );

        let error = provisioner.provision().await.expect_err("invalid seat");
        assert!(matches!(
            error,
            DesktopAudioProvisionError::InvalidConfig { .. }
        ));
        assert!(runner.calls().is_empty());
    }
}
