// SPDX-License-Identifier: AGPL-3.0-only
//! Opt-in persistence for durable audio routing intent.
//!
//! Plumb identities, matching preferences, desired routes, mix-bus intent,
//! default policy, an optional selected output endpoint identity, and
//! explicitly opted-in reconciliation intent are stored. Runtime object IDs,
//! meters, realized bus states, and current backend state are not.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::error::AudioError;
use crate::model::{AudioDefaultPolicy, AudioDirection};

pub const AUDIO_INTENT_STORE_SCHEMA_VERSION: u16 = 7;
const LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V1: u16 = 1;
const LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V2: u16 = 2;
const LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V3: u16 = 3;
const LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V4: u16 = 4;
const LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V5: u16 = 5;
const LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V6: u16 = 6;
const AUDIO_INTENT_STORE_SCHEMA_VERSION_V6: u16 = 6;
pub const MAX_AUDIO_INTENT_STORE_BYTES: u64 = 256 * 1024;
pub const MAX_AUDIO_INTENT_PLUMBS: usize = 1024;
pub const MAX_AUDIO_INTENT_ROUTES: usize = 2048;
pub const MAX_AUDIO_INTENT_MIX_BUSES: usize = 64;
pub const MAX_AUDIO_INTENT_ENDPOINT_LAYOUTS: usize = 128;
pub const MAX_AUDIO_INTENT_BUS_INPUTS: usize = 128;
pub const MAX_AUDIO_INTENT_TOTAL_BUS_INPUTS: usize = 1024;
pub const MAX_AUDIO_INTENT_ID_BYTES: usize = 128;
pub const MAX_AUDIO_INTENT_NAME_BYTES: usize = 256;

const MAX_SELECTOR_BYTES: usize = 1024;
const MAX_APPLICATION_ID_BYTES: usize = 512;

/// Versioned contents of the opt-in audio intent file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentDocument {
    pub schema_version: u16,
    pub plumbs: Vec<AudioIntentPlumb>,
    pub routes: Vec<AudioIntentRoute>,
    /// Durable mix-bus definitions. Backends that do not realize buses retain
    /// them as intent and must not report them as active.
    #[serde(default)]
    pub mix_buses: Vec<AudioIntentMixBus>,
    pub default_policy: AudioDefaultPolicy,
    /// Durable preferred render endpoint for `keep_selected_routes`.
    #[serde(default)]
    pub selected_output_id: Option<String>,
    /// Saved native Windows speaker masks keyed by durable Windows endpoint
    /// IDs. These are desired native settings, not route channel maps.
    #[serde(default)]
    pub endpoint_layouts: Vec<AudioIntentEndpointLayout>,
}

impl Default for AudioIntentDocument {
    fn default() -> Self {
        Self {
            schema_version: AUDIO_INTENT_STORE_SCHEMA_VERSION,
            plumbs: Vec::new(),
            routes: Vec::new(),
            mix_buses: Vec::new(),
            default_policy: AudioDefaultPolicy::FollowSystem,
            selected_output_id: None,
            endpoint_layouts: Vec::new(),
        }
    }
}

/// Desired native speaker layout for one durable Windows endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentEndpointLayout {
    pub endpoint_id: String,
    pub channel_mask: u32,
}

/// Persistent logical endpoint and user-supplied matching preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentPlumb {
    /// Durable Ozma identity, not a backend object ID.
    pub id: String,
    pub name: String,
    pub kind: AudioIntentPlumbKind,
    pub direction: AudioDirection,
    pub matching: AudioMatchPreference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioIntentPlumbKind {
    Application,
    PhysicalDevice,
    VirtualDevice,
    Network,
    Service,
    MixBus,
}

/// Optional identity preferences used to re-find an app or device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioMatchPreference {
    pub application_id: Option<String>,
    pub executable_path: Option<String>,
    /// Optional GSMTC application identity used only to associate media
    /// sessions with this application Plumb. It is never a process matcher.
    #[serde(default)]
    pub media_application_id: Option<String>,
    pub device: Option<AudioDeviceMatch>,
}

/// Stable device selectors only; never the active runtime endpoint handle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioDeviceMatch {
    pub stable_id: Option<String>,
    pub container_id: Option<String>,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub friendly_name: Option<String>,
}

/// Desired route between two durable Plumb identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentRoute {
    pub id: String,
    pub source_id: String,
    pub destination_id: String,
    pub enabled: bool,
    /// Durable default-off opt-in for the experimental Windows relay
    /// reconciler. It does not apply the saved OS route.
    #[serde(default)]
    pub experimental_auto_reconcile: bool,
    /// Per-output gain in millidecibels. Range: -60 dB to +12 dB.
    /// This is applied only by the experimental Windows relay renderer.
    #[serde(default)]
    pub gain_millidb: i32,
    /// Mute this route's experimental relay output.
    #[serde(default)]
    pub muted: bool,
    /// Optional per-output-channel source selector. Experimental relay only;
    /// requires equal source/endpoint channel counts. Indices are zero-based.
    #[serde(default)]
    pub channel_map: Option<Vec<u8>>,
}

/// Durable description of a user-mode sum bus. This is intent only; it does
/// not imply that the current backend creates or applies a bus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentMixBus {
    /// Stable ID of the corresponding `MixBus` Plumb.
    pub id: String,
    pub output_format: AudioIntentBusFormat,
    /// Master output gain in millidecibels, bounded to -60..+12 dB.
    pub master_gain_millidb: i32,
    pub master_muted: bool,
    pub inputs: Vec<AudioIntentMixBusInput>,
}

/// Uncompressed format for a logical mix-bus output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioIntentBusSampleFormat {
    Pcm16,
    Pcm24,
    Pcm32,
    Float32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentBusFormat {
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub sample_format: AudioIntentBusSampleFormat,
}

/// One stable source contribution to a mix bus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioIntentMixBusInput {
    pub id: String,
    /// ID of an application Plumb or another mix bus output.
    pub source_id: String,
    /// Input gain in millidecibels, bounded to -60..+12 dB.
    pub gain_millidb: i32,
    /// Pan in thousandths, from -1000 (left) to +1000 (right).
    pub pan_milli: i16,
    pub muted: bool,
    pub solo: bool,
    pub phase_invert: bool,
    /// Optional output-channel-to-source-channel selector (zero-based).
    /// Duplicate indices copy a channel; no implicit summing/downmix occurs.
    #[serde(default)]
    pub channel_routing: Option<Vec<u8>>,
}

/// A bounded JSON store. Construction is opt-in; no file access occurs until
/// load or save is called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioIntentStore {
    path: PathBuf,
}

impl AudioIntentStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load and validate the document. A missing file means empty defaults.
    pub fn load(&self) -> Result<AudioIntentDocument, AudioError> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AudioIntentDocument::default());
            }
            Err(error) => return Err(self.io_error("inspect", error)),
        };
        reject_file_metadata(&self.path, &metadata)?;
        check_size(&self.path, metadata.len())?;

        let file = open_store_file(&self.path).map_err(|error| self.io_error("open", error))?;
        let opened_metadata = file
            .metadata()
            .map_err(|error| self.io_error("inspect opened file", error))?;
        reject_file_metadata(&self.path, &opened_metadata)?;
        check_size(&self.path, opened_metadata.len())?;

        let mut bytes = Vec::with_capacity(
            usize::try_from(opened_metadata.len())
                .unwrap_or(0)
                .min(MAX_AUDIO_INTENT_STORE_BYTES as usize),
        );
        file.take(MAX_AUDIO_INTENT_STORE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| self.io_error("read", error))?;
        check_size(&self.path, bytes.len() as u64)?;

        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| invalid("document", format!("invalid JSON: {error}")))?;
        let version = read_schema_version(&value)?;
        if version > AUDIO_INTENT_STORE_SCHEMA_VERSION {
            return Err(AudioError::Unsupported {
                feature: format!("audio intent schema version {version}"),
                remediation: format!(
                    "Upgrade Ozma to read schema version {version}; {} was left unchanged.",
                    self.path.display()
                ),
            });
        }
        if version != AUDIO_INTENT_STORE_SCHEMA_VERSION
            && version != LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V1
            && version != LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V2
            && version != LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V3
            && version != LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V4
            && version != LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V5
            && version != LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V6
        {
            return Err(invalid(
                "schema_version",
                format!("unsupported version {version}"),
            ));
        }

        reject_legacy_auto_reconcile_opt_in(&value)?;
        reject_legacy_route_controls(&value)?;
        reject_legacy_channel_map(&value)?;
        reject_legacy_mix_buses(&value)?;
        reject_legacy_endpoint_layouts(&value)?;
        let mut document: AudioIntentDocument = serde_json::from_value(value)
            .map_err(|error| invalid("document", format!("invalid JSON: {error}")))?;
        if version == LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V1
            && document.selected_output_id.is_some()
        {
            return Err(invalid("selected_output_id", "requires schema version 2"));
        }
        if version != AUDIO_INTENT_STORE_SCHEMA_VERSION {
            document.schema_version = AUDIO_INTENT_STORE_SCHEMA_VERSION;
        }
        validate_document(&document)?;
        Ok(document)
    }

    /// Validate and atomically replace the configured file.
    pub fn save(&self, document: &AudioIntentDocument) -> Result<(), AudioError> {
        validate_document(document)?;
        let json = serde_json::to_vec(document)
            .map_err(|error| invalid("document", format!("serialization failed: {error}")))?;
        check_size(&self.path, json.len() as u64)?;

        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent_metadata = fs::metadata(parent)
            .map_err(|error| self.io_error("inspect parent directory", error))?;
        if !parent_metadata.is_dir() {
            return Err(invalid("path", "parent is not a directory"));
        }
        reject_existing_target(&self.path)?;

        let mut temporary = NamedTempFile::new_in(parent)
            .map_err(|error| self.io_error("create temporary file", error))?;
        temporary
            .write_all(&json)
            .map_err(|error| self.io_error("write temporary file", error))?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| self.io_error("sync temporary file", error))?;
        reject_existing_target(&self.path)?;
        temporary
            .persist(&self.path)
            .map_err(|error| self.io_error("atomically replace store", error.error))?;
        Ok(())
    }

    fn io_error(&self, operation: &str, error: std::io::Error) -> AudioError {
        AudioError::unavailable(
            self.path.display().to_string(),
            format!("could not {operation} audio intent store: {error}"),
            "Check the configured file path and parent directory permissions, then retry.",
        )
    }
}

fn open_store_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT opens the reparse point itself.
        options.custom_flags(0x0020_0000);
    }
    options.open(path)
}

fn reject_file_metadata(path: &Path, metadata: &std::fs::Metadata) -> Result<(), AudioError> {
    if metadata.file_type().is_symlink() {
        return Err(invalid("file", format!("{} is a symlink", path.display())));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid(
                "file",
                format!("{} is a reparse point", path.display()),
            ));
        }
    }
    if !metadata.is_file() {
        return Err(invalid(
            "file",
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(())
}

fn reject_existing_target(path: &Path) -> Result<(), AudioError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => reject_file_metadata(path, &metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AudioError::unavailable(
            path.display().to_string(),
            format!("could not inspect audio intent store target: {error}"),
            "Check the configured file path and retry.",
        )),
    }
}

fn check_size(path: &Path, size: u64) -> Result<(), AudioError> {
    if size > MAX_AUDIO_INTENT_STORE_BYTES {
        return Err(invalid(
            "file",
            format!(
                "{} is {size} bytes; the limit is {MAX_AUDIO_INTENT_STORE_BYTES}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn read_schema_version(value: &Value) -> Result<u16, AudioError> {
    let version = value
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("schema_version", "must be an unsigned integer"))?;
    u16::try_from(version).map_err(|_| invalid("schema_version", "is out of range"))
}

/// Reject an explicit opt-in stored under a schema version that predates the
/// field, while allowing absent and explicit-false values to migrate safely.
pub fn reject_legacy_auto_reconcile_opt_in(value: &Value) -> Result<(), AudioError> {
    let schema_version = read_schema_version(value)?;
    if schema_version >= LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V3 {
        return Ok(());
    }
    let has_legacy_opt_in = value
        .get("routes")
        .and_then(Value::as_array)
        .is_some_and(|routes| {
            routes.iter().any(|route| {
                route
                    .get("experimental_auto_reconcile")
                    .and_then(Value::as_bool)
                    == Some(true)
            })
        });
    if has_legacy_opt_in {
        return Err(invalid(
            "experimental_auto_reconcile",
            "true requires schema version 3",
        ));
    }
    Ok(())
}

/// Older documents migrate route controls to unity gain and unmuted. Reject
/// non-default values if someone inserted these newer fields without bumping
/// the document schema.
pub fn reject_legacy_route_controls(value: &Value) -> Result<(), AudioError> {
    if read_schema_version(value)? >= LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V4 {
        return Ok(());
    }
    let has_non_default_control =
        value
            .get("routes")
            .and_then(Value::as_array)
            .is_some_and(|routes| {
                routes.iter().any(|route| {
                    route
                        .get("gain_millidb")
                        .and_then(Value::as_i64)
                        .is_some_and(|gain| gain != 0)
                        || route.get("muted").and_then(Value::as_bool) == Some(true)
                })
            });
    if has_non_default_control {
        return Err(invalid(
            "route controls",
            "non-default gain or mute requires schema version 4",
        ));
    }
    Ok(())
}

/// Reject non-null channel maps stored under a schema predating channel maps.
pub fn reject_legacy_channel_map(value: &Value) -> Result<(), AudioError> {
    if read_schema_version(value)? >= LEGACY_AUDIO_INTENT_STORE_SCHEMA_VERSION_V5 {
        return Ok(());
    }
    let has_legacy_channel_map =
        value
            .get("routes")
            .and_then(Value::as_array)
            .is_some_and(|routes| {
                routes
                    .iter()
                    .any(|route| route.get("channel_map").is_some_and(|map| !map.is_null()))
            });
    if has_legacy_channel_map {
        return Err(invalid("channel_map", "requires schema version 5"));
    }
    Ok(())
}

/// Reject non-empty mix-bus definitions under a schema predating buses.
pub fn reject_legacy_mix_buses(value: &Value) -> Result<(), AudioError> {
    if read_schema_version(value)? >= AUDIO_INTENT_STORE_SCHEMA_VERSION_V6 {
        return Ok(());
    }
    let has_legacy_mix_buses = value
        .get("mix_buses")
        .and_then(Value::as_array)
        .is_some_and(|buses| !buses.is_empty());
    if has_legacy_mix_buses {
        return Err(invalid("mix_buses", "requires schema version 6"));
    }
    Ok(())
}

/// Reject saved Windows endpoint layouts under a schema predating profiles.
pub fn reject_legacy_endpoint_layouts(value: &Value) -> Result<(), AudioError> {
    if read_schema_version(value)? >= AUDIO_INTENT_STORE_SCHEMA_VERSION {
        return Ok(());
    }
    if value
        .get("endpoint_layouts")
        .and_then(Value::as_array)
        .is_some_and(|layouts| !layouts.is_empty())
    {
        return Err(invalid("endpoint_layouts", "requires schema version 7"));
    }
    Ok(())
}

fn validate_document(document: &AudioIntentDocument) -> Result<(), AudioError> {
    if document.schema_version != AUDIO_INTENT_STORE_SCHEMA_VERSION {
        return Err(invalid(
            "schema_version",
            format!("must be {AUDIO_INTENT_STORE_SCHEMA_VERSION}"),
        ));
    }
    if document.plumbs.len() > MAX_AUDIO_INTENT_PLUMBS {
        return Err(invalid(
            "plumbs",
            format!("count exceeds {MAX_AUDIO_INTENT_PLUMBS}"),
        ));
    }
    if document.routes.len() > MAX_AUDIO_INTENT_ROUTES {
        return Err(invalid(
            "routes",
            format!("count exceeds {MAX_AUDIO_INTENT_ROUTES}"),
        ));
    }
    if document.mix_buses.len() > MAX_AUDIO_INTENT_MIX_BUSES {
        return Err(invalid(
            "mix_buses",
            format!("count exceeds {MAX_AUDIO_INTENT_MIX_BUSES}"),
        ));
    }
    if document.endpoint_layouts.len() > MAX_AUDIO_INTENT_ENDPOINT_LAYOUTS {
        return Err(invalid(
            "endpoint_layouts",
            format!("count exceeds {MAX_AUDIO_INTENT_ENDPOINT_LAYOUTS}"),
        ));
    }
    if let Some(selected_output_id) = &document.selected_output_id {
        validate_text("selected_output_id", selected_output_id, MAX_SELECTOR_BYTES)?;
    }

    let mut layout_endpoint_ids =
        std::collections::HashSet::with_capacity(document.endpoint_layouts.len());
    for layout in &document.endpoint_layouts {
        validate_windows_endpoint_id("endpoint_layouts.endpoint_id", &layout.endpoint_id)?;
        if layout.channel_mask == 0 || layout.channel_mask & !0x0003_ffff != 0 {
            return Err(invalid(
                "endpoint_layouts.channel_mask",
                "must be a non-zero Windows speaker-position mask using bits 0 through 17",
            ));
        }
        if !layout_endpoint_ids.insert(layout.endpoint_id.as_str()) {
            return Err(invalid(
                "endpoint_layouts.endpoint_id",
                format!("duplicate endpoint profile {}", layout.endpoint_id),
            ));
        }
    }

    let mut plumb_ids = std::collections::HashSet::with_capacity(document.plumbs.len());
    let mut plumbs_by_id = std::collections::HashMap::with_capacity(document.plumbs.len());
    let mut media_identities = std::collections::HashSet::new();
    for plumb in &document.plumbs {
        validate_id("plumb id", &plumb.id)?;
        validate_text("plumb name", &plumb.name, MAX_AUDIO_INTENT_NAME_BYTES)?;
        if !plumb_ids.insert(plumb.id.as_str()) {
            return Err(invalid("plumb id", format!("duplicate ID {}", plumb.id)));
        }
        if let Some(media_id) = plumb.matching.media_application_id.as_deref() {
            if !media_identities.insert(media_id) {
                return Err(invalid(
                    "media_application_id",
                    format!("duplicate association for {media_id}"),
                ));
            }
        }
        plumbs_by_id.insert(plumb.id.as_str(), plumb);
        if plumb.kind == AudioIntentPlumbKind::MixBus
            && plumb.direction != AudioDirection::Bidirectional
        {
            return Err(invalid("mix bus direction", "must be bidirectional"));
        }
        validate_matching(&plumb.kind, &plumb.matching)?;
    }

    let mut bus_ids = std::collections::HashSet::with_capacity(document.mix_buses.len());
    for bus in &document.mix_buses {
        validate_id("mix bus id", &bus.id)?;
        if !bus_ids.insert(bus.id.as_str()) {
            return Err(invalid("mix bus id", format!("duplicate ID {}", bus.id)));
        }
        match plumbs_by_id.get(bus.id.as_str()) {
            Some(plumb) if plumb.kind == AudioIntentPlumbKind::MixBus => {}
            Some(_) => {
                return Err(invalid(
                    "mix bus id",
                    "must match a Plumb with kind mix_bus",
                ));
            }
            None => {
                return Err(invalid(
                    "mix bus id",
                    "must match an existing mix_bus Plumb",
                ));
            }
        }
    }
    if document.plumbs.iter().any(|plumb| {
        plumb.kind == AudioIntentPlumbKind::MixBus && !bus_ids.contains(plumb.id.as_str())
    }) {
        return Err(invalid(
            "mix_buses",
            "every mix_bus Plumb requires exactly one bus configuration",
        ));
    }
    let mut total_bus_inputs = 0usize;
    for bus in &document.mix_buses {
        validate_bus_format(&bus.output_format)?;
        if !(-60_000..=12_000).contains(&bus.master_gain_millidb) {
            return Err(invalid(
                "master_gain_millidb",
                "must be between -60000 and 12000 millidecibels",
            ));
        }
        if bus.inputs.len() > MAX_AUDIO_INTENT_BUS_INPUTS {
            return Err(invalid(
                "mix bus inputs",
                format!("count exceeds {MAX_AUDIO_INTENT_BUS_INPUTS}"),
            ));
        }
        total_bus_inputs = total_bus_inputs
            .checked_add(bus.inputs.len())
            .ok_or_else(|| invalid("mix bus inputs", "total count overflowed"))?;
        if total_bus_inputs > MAX_AUDIO_INTENT_TOTAL_BUS_INPUTS {
            return Err(invalid(
                "mix bus inputs",
                format!("total count exceeds {MAX_AUDIO_INTENT_TOTAL_BUS_INPUTS}"),
            ));
        }
        let mut input_ids = std::collections::HashSet::with_capacity(bus.inputs.len());
        for input in &bus.inputs {
            validate_id("mix bus input id", &input.id)?;
            validate_id("mix bus input source_id", &input.source_id)?;
            if !input_ids.insert(input.id.as_str()) {
                return Err(invalid(
                    "mix bus input id",
                    format!("duplicate ID {} in bus {}", input.id, bus.id),
                ));
            }
            if !(-60_000..=12_000).contains(&input.gain_millidb) {
                return Err(invalid(
                    "mix bus input gain_millidb",
                    "must be between -60000 and 12000 millidecibels",
                ));
            }
            if !(-1000..=1000).contains(&input.pan_milli) {
                return Err(invalid(
                    "mix bus input pan_milli",
                    "must be between -1000 and 1000",
                ));
            }
            if let Some(channel_routing) = &input.channel_routing {
                validate_bus_channel_routing(channel_routing, bus.output_format.channels)?;
            }
            if input.source_id == bus.id {
                return Err(invalid("mix bus inputs", "bus cannot feed itself"));
            }
            let Some(source) = plumbs_by_id.get(input.source_id.as_str()) else {
                return Err(invalid(
                    "mix bus input source_id",
                    format!("references missing source {}", input.source_id),
                ));
            };
            if !matches!(
                source.direction,
                AudioDirection::Source | AudioDirection::Bidirectional
            ) {
                return Err(invalid(
                    "mix bus input source_id",
                    "must reference a source or mix bus Plumb",
                ));
            }
        }
    }
    validate_mix_bus_acyclic(&document.mix_buses)?;

    let mut route_ids = std::collections::HashSet::with_capacity(document.routes.len());
    for route in &document.routes {
        validate_id("route id", &route.id)?;
        validate_id("route source_id", &route.source_id)?;
        validate_id("route destination_id", &route.destination_id)?;
        if !route_ids.insert(route.id.as_str()) {
            return Err(invalid("route id", format!("duplicate ID {}", route.id)));
        }
        if route.source_id == route.destination_id {
            return Err(invalid("route endpoints", "self-routes are not allowed"));
        }
        if !(-60_000..=12_000).contains(&route.gain_millidb) {
            return Err(invalid(
                "gain_millidb",
                "must be between -60000 and 12000 millidecibels",
            ));
        }
        if let Some(channel_map) = &route.channel_map {
            validate_channel_map(channel_map)?;
        }
        let Some(source) = plumbs_by_id.get(route.source_id.as_str()) else {
            return Err(invalid("route source_id", "references a missing Plumb"));
        };
        let Some(destination) = plumbs_by_id.get(route.destination_id.as_str()) else {
            return Err(invalid(
                "route destination_id",
                "references a missing Plumb",
            ));
        };
        if destination.kind == AudioIntentPlumbKind::MixBus {
            return Err(invalid(
                "route destination_id",
                "mix bus connections must be declared as bus inputs",
            ));
        }
        if !matches!(
            source.direction,
            AudioDirection::Source | AudioDirection::Bidirectional
        ) {
            return Err(invalid(
                "route source_id",
                "source Plumb direction must be source or bidirectional",
            ));
        }
        if !matches!(
            destination.direction,
            AudioDirection::Sink | AudioDirection::Bidirectional
        ) {
            return Err(invalid(
                "route destination_id",
                "destination Plumb direction must be sink or bidirectional",
            ));
        }
    }
    Ok(())
}

/// Validate a durable endpoint identity emitted by the Windows Core Audio
/// backend, rather than accepting an ephemeral runtime endpoint handle.
pub fn validate_windows_endpoint_id(field: &str, endpoint_id: &str) -> Result<(), AudioError> {
    const PREFIX: &str = "windows.wasapi:";
    validate_text(field, endpoint_id, 2048)?;
    let raw_id = endpoint_id.strip_prefix(PREFIX).unwrap_or_default();
    if raw_id.is_empty() {
        return Err(invalid(
            field,
            "must be a durable windows.wasapi endpoint ID",
        ));
    }
    Ok(())
}

fn validate_bus_format(format: &AudioIntentBusFormat) -> Result<(), AudioError> {
    if !(8_000..=192_000).contains(&format.sample_rate_hz) {
        return Err(invalid(
            "mix bus sample_rate_hz",
            "must be between 8000 and 192000",
        ));
    }
    if !(1..=8).contains(&format.channels) {
        return Err(invalid("mix bus channels", "must be between 1 and 8"));
    }
    Ok(())
}

fn validate_bus_channel_routing(routing: &[u8], output_channels: u8) -> Result<(), AudioError> {
    if routing.len() != usize::from(output_channels) {
        return Err(invalid(
            "mix bus channel_routing",
            "must have one source selector per bus output channel",
        ));
    }
    if routing.iter().any(|&channel| channel >= 8) {
        return Err(invalid(
            "mix bus channel_routing",
            "source channel selectors must be between 0 and 7",
        ));
    }
    Ok(())
}

fn validate_mix_bus_acyclic(buses: &[AudioIntentMixBus]) -> Result<(), AudioError> {
    fn visit(
        index: usize,
        buses: &[AudioIntentMixBus],
        indexes: &std::collections::HashMap<&str, usize>,
        visiting: &mut std::collections::HashSet<usize>,
        visited: &mut std::collections::HashSet<usize>,
    ) -> Result<(), AudioError> {
        if visited.contains(&index) {
            return Ok(());
        }
        if !visiting.insert(index) {
            return Err(invalid("mix bus inputs", "mix bus graph contains a cycle"));
        }
        for input in &buses[index].inputs {
            if let Some(&source_index) = indexes.get(input.source_id.as_str()) {
                visit(source_index, buses, indexes, visiting, visited)?;
            }
        }
        visiting.remove(&index);
        visited.insert(index);
        Ok(())
    }

    let indexes = buses
        .iter()
        .enumerate()
        .map(|(index, bus)| (bus.id.as_str(), index))
        .collect::<std::collections::HashMap<_, _>>();
    let mut visiting = std::collections::HashSet::new();
    let mut visited = std::collections::HashSet::new();
    for index in 0..buses.len() {
        visit(index, buses, &indexes, &mut visiting, &mut visited)?;
    }
    Ok(())
}

pub fn validate_channel_map(channel_map: &[u8]) -> Result<(), AudioError> {
    if !(1..=8).contains(&channel_map.len()) {
        return Err(invalid(
            "channel_map",
            "must contain between 1 and 8 channels",
        ));
    }
    if channel_map.iter().any(|&input_channel| input_channel >= 8) {
        return Err(invalid(
            "channel_map",
            "each source index must be between 0 and 7",
        ));
    }
    Ok(())
}

fn validate_matching(
    kind: &AudioIntentPlumbKind,
    matching: &AudioMatchPreference,
) -> Result<(), AudioError> {
    if let Some(value) = &matching.application_id {
        validate_text("application_id", value, MAX_APPLICATION_ID_BYTES)?;
    }
    if let Some(value) = &matching.executable_path {
        validate_text("executable_path", value, MAX_SELECTOR_BYTES)?;
    }
    if let Some(value) = &matching.media_application_id {
        validate_text("media_application_id", value, MAX_SELECTOR_BYTES)?;
        if value.trim().is_empty() {
            return Err(invalid("media_application_id", "must not be empty"));
        }
        if *kind != AudioIntentPlumbKind::Application {
            return Err(invalid(
                "media_application_id",
                "is only valid for an application Plumb",
            ));
        }
    }
    if let Some(device) = &matching.device {
        let fields = [
            device.stable_id.as_deref(),
            device.container_id.as_deref(),
            device.friendly_name.as_deref(),
        ];
        for value in fields.into_iter().flatten() {
            validate_text("device selector", value, MAX_SELECTOR_BYTES)?;
        }
        let has_selector = fields.into_iter().any(|value| value.is_some())
            || device.vendor_id.is_some()
            || device.product_id.is_some();
        if !has_selector {
            return Err(invalid(
                "device selector",
                "must contain at least one value",
            ));
        }
        if device.vendor_id.is_some() != device.product_id.is_some()
            && fields.into_iter().all(|value| value.is_none())
        {
            return Err(invalid(
                "device selector",
                "vendor_id and product_id must be provided together unless another selector is set",
            ));
        }
    }
    match kind {
        AudioIntentPlumbKind::Application => {
            if matching.application_id.is_none() && matching.executable_path.is_none() {
                return Err(invalid(
                    "application matcher",
                    "requires an app ID or executable path",
                ));
            }
            if matching.device.is_some() {
                return Err(invalid(
                    "application matcher",
                    "cannot contain a device selector",
                ));
            }
        }
        AudioIntentPlumbKind::PhysicalDevice | AudioIntentPlumbKind::VirtualDevice => {
            if matching.device.is_none() {
                return Err(invalid("device matcher", "requires a device selector"));
            }
            if matching.application_id.is_some()
                || matching.executable_path.is_some()
                || matching.media_application_id.is_some()
            {
                return Err(invalid("device matcher", "cannot contain app selectors"));
            }
        }
        AudioIntentPlumbKind::MixBus => {
            if matching.application_id.is_some()
                || matching.executable_path.is_some()
                || matching.media_application_id.is_some()
                || matching.device.is_some()
            {
                return Err(invalid("mix bus matcher", "must not contain selectors"));
            }
        }
        AudioIntentPlumbKind::Network | AudioIntentPlumbKind::Service => {}
    }
    Ok(())
}

fn validate_id(field: &str, value: &str) -> Result<(), AudioError> {
    validate_text(field, value, MAX_AUDIO_INTENT_ID_BYTES)?;
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
    {
        return Err(invalid(
            field,
            "contains characters outside the stable ID alphabet",
        ));
    }
    Ok(())
}

fn validate_text(field: &str, value: &str, max_bytes: usize) -> Result<(), AudioError> {
    if value.is_empty() || value.trim() != value {
        return Err(invalid(
            field,
            "must be non-empty and have no outer whitespace",
        ));
    }
    if value.len() > max_bytes {
        return Err(invalid(
            field,
            format!("exceeds the {max_bytes}-byte limit"),
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(invalid(field, "must not contain control characters"));
    }
    Ok(())
}

fn invalid(field: &str, reason: impl Into<String>) -> AudioError {
    AudioError::InvalidSpec {
        field: format!("audio intent store {field}"),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn older_routes_migrate_newer_fields_to_defaults() {
        for version in [1, 2, 3, 4, 5, 6] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("intent.json");
            let auto_reconcile = version == 3;
            let mut json = serde_json::json!({
                "schema_version": version,
                "plumbs": [
                    {"id":"app","name":"App","kind":"application","direction":"source","matching":{"application_id":"exe:c:\\app.exe"}},
                    {"id":"sink","name":"Sink","kind":"physical_device","direction":"sink","matching":{"device":{"stable_id":"device-1"}}}
                ],
                "routes": [{"id":"route-1","source_id":"app","destination_id":"sink","enabled":true,"experimental_auto_reconcile":auto_reconcile}],
                "default_policy": "follow_system"
            });
            if version >= 4 {
                json["routes"][0]["gain_millidb"] = serde_json::json!(-1200);
                json["routes"][0]["muted"] = serde_json::json!(true);
            }
            if version == 5 {
                json["routes"][0]["channel_map"] = serde_json::json!([1, 0]);
            }
            fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
            let loaded = AudioIntentStore::new(path).load().unwrap();
            assert_eq!(loaded.schema_version, AUDIO_INTENT_STORE_SCHEMA_VERSION);
            assert!(loaded.plumbs[0].matching.media_application_id.is_none());
            assert_eq!(
                loaded.routes[0].gain_millidb,
                if version >= 4 { -1200 } else { 0 }
            );
            assert_eq!(loaded.routes[0].muted, version >= 4);
            assert_eq!(
                loaded.routes[0].channel_map,
                (version == 5).then(|| vec![1, 0])
            );
            assert_eq!(loaded.routes[0].experimental_auto_reconcile, auto_reconcile);
            assert!(loaded.mix_buses.is_empty());
        }
    }

    #[test]
    fn media_application_identity_is_a_separate_persistent_matcher() {
        let mut document = AudioIntentDocument::default();
        document.plumbs.push(AudioIntentPlumb {
            id: "app".to_owned(),
            name: "App".to_owned(),
            kind: AudioIntentPlumbKind::Application,
            direction: AudioDirection::Source,
            matching: AudioMatchPreference {
                application_id: Some("exe:c:\\app.exe".to_owned()),
                media_application_id: Some("Vendor.Player_123!App".to_owned()),
                ..AudioMatchPreference::default()
            },
        });

        validate_document(&document).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let store = AudioIntentStore::new(directory.path().join("intent.json"));
        store.save(&document).unwrap();
        let decoded = store.load().unwrap();
        assert_eq!(
            decoded.plumbs[0].matching.media_application_id.as_deref(),
            Some("Vendor.Player_123!App")
        );

        document.plumbs.push(AudioIntentPlumb {
            id: "app-two".to_owned(),
            name: "Second App".to_owned(),
            kind: AudioIntentPlumbKind::Application,
            direction: AudioDirection::Source,
            matching: AudioMatchPreference {
                application_id: Some("exe:c:\\second.exe".to_owned()),
                media_application_id: Some("Vendor.Player_123!App".to_owned()),
                ..AudioMatchPreference::default()
            },
        });
        assert!(validate_document(&document).is_err());

        let mut non_application = AudioIntentDocument::default();
        non_application.plumbs.push(AudioIntentPlumb {
            id: "speaker".to_owned(),
            name: "Speaker".to_owned(),
            kind: AudioIntentPlumbKind::PhysicalDevice,
            direction: AudioDirection::Sink,
            matching: AudioMatchPreference {
                media_application_id: Some("Vendor.Player_123!App".to_owned()),
                device: Some(AudioDeviceMatch {
                    stable_id: Some("device-1".to_owned()),
                    ..AudioDeviceMatch::default()
                }),
                ..AudioMatchPreference::default()
            },
        });
        assert!(validate_document(&non_application).is_err());
    }

    fn mix_bus_document() -> AudioIntentDocument {
        let mut document = AudioIntentDocument::default();
        document.plumbs = vec![
            AudioIntentPlumb {
                id: "app".to_owned(),
                name: "App".to_owned(),
                kind: AudioIntentPlumbKind::Application,
                direction: AudioDirection::Source,
                matching: AudioMatchPreference {
                    application_id: Some("exe:c:\\app.exe".to_owned()),
                    ..AudioMatchPreference::default()
                },
            },
            AudioIntentPlumb {
                id: "bus-main".to_owned(),
                name: "Main Mix".to_owned(),
                kind: AudioIntentPlumbKind::MixBus,
                direction: AudioDirection::Bidirectional,
                matching: AudioMatchPreference::default(),
            },
            AudioIntentPlumb {
                id: "sink".to_owned(),
                name: "Speakers".to_owned(),
                kind: AudioIntentPlumbKind::PhysicalDevice,
                direction: AudioDirection::Sink,
                matching: AudioMatchPreference {
                    device: Some(AudioDeviceMatch {
                        stable_id: Some("device-1".to_owned()),
                        ..AudioDeviceMatch::default()
                    }),
                    ..AudioMatchPreference::default()
                },
            },
        ];
        document.mix_buses = vec![AudioIntentMixBus {
            id: "bus-main".to_owned(),
            output_format: AudioIntentBusFormat {
                sample_rate_hz: 48_000,
                channels: 2,
                sample_format: AudioIntentBusSampleFormat::Float32,
            },
            master_gain_millidb: 0,
            master_muted: false,
            inputs: vec![AudioIntentMixBusInput {
                id: "input-app".to_owned(),
                source_id: "app".to_owned(),
                gain_millidb: 0,
                pan_milli: 0,
                muted: false,
                solo: false,
                phase_invert: false,
                channel_routing: None,
            }],
        }];
        document.routes.push(AudioIntentRoute {
            id: "bus-to-speakers".to_owned(),
            source_id: "bus-main".to_owned(),
            destination_id: "sink".to_owned(),
            enabled: true,
            experimental_auto_reconcile: false,
            gain_millidb: 0,
            muted: false,
            channel_map: None,
        });
        document
    }

    #[test]
    fn mix_bus_contract_serializes_and_routes_by_its_plumb_id() {
        let document = mix_bus_document();
        validate_document(&document).unwrap();
        let value = serde_json::to_value(&document).unwrap();
        assert_eq!(value["mix_buses"][0]["id"], "bus-main");
        assert_eq!(value["mix_buses"][0]["inputs"][0]["source_id"], "app");
        let roundtrip: AudioIntentDocument = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip, document);
    }

    #[test]
    fn endpoint_layout_profiles_roundtrip_and_validate_stable_windows_ids() {
        let directory = tempfile::tempdir().unwrap();
        let store = AudioIntentStore::new(directory.path().join("intent.json"));
        let mut document = AudioIntentDocument::default();
        document.endpoint_layouts.push(AudioIntentEndpointLayout {
            endpoint_id: "windows.wasapi:{0.0.0.00000000}.{abc}".to_owned(),
            channel_mask: 0x3f,
        });
        store.save(&document).unwrap();
        assert_eq!(store.load().unwrap(), document);

        let mut duplicate = document.clone();
        duplicate
            .endpoint_layouts
            .push(duplicate.endpoint_layouts[0].clone());
        assert!(validate_document(&duplicate).is_err());

        let mut malformed = document.clone();
        malformed.endpoint_layouts[0].endpoint_id = "runtime-endpoint-7".to_owned();
        assert!(validate_document(&malformed).is_err());

        let mut invalid_mask = document;
        invalid_mask.endpoint_layouts[0].channel_mask = 0x40000;
        assert!(validate_document(&invalid_mask).is_err());
    }

    #[test]
    fn schema_six_migrates_mix_buses_without_endpoint_profiles() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("intent.json");
        let mut json = serde_json::to_value(mix_bus_document()).unwrap();
        json["schema_version"] = serde_json::json!(6);
        json.as_object_mut().unwrap().remove("endpoint_layouts");
        fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let loaded = AudioIntentStore::new(path).load().unwrap();
        assert_eq!(loaded.schema_version, AUDIO_INTENT_STORE_SCHEMA_VERSION);
        assert!(loaded.endpoint_layouts.is_empty());
        assert_eq!(loaded.mix_buses.len(), 1);
    }

    #[test]
    fn version_five_rejects_nonempty_mix_bus_data() {
        let value = serde_json::json!({
            "schema_version": 5,
            "plumbs": [],
            "routes": [],
            "default_policy": "follow_system",
            "mix_buses": [{"id": "unexpected"}]
        });
        assert!(reject_legacy_mix_buses(&value).is_err());
    }

    #[test]
    fn mix_bus_validation_bounds_fields_and_references() {
        let mut document = mix_bus_document();
        validate_document(&document).unwrap();

        document.mix_buses[0].output_format.channels = 9;
        assert!(validate_document(&document).is_err());
        document.mix_buses[0].output_format.channels = 2;

        document.mix_buses[0].output_format.sample_rate_hz = 7_999;
        assert!(validate_document(&document).is_err());
        document.mix_buses[0].output_format.sample_rate_hz = 48_000;

        document.mix_buses[0].inputs[0].pan_milli = 1001;
        assert!(validate_document(&document).is_err());
        document.mix_buses[0].inputs[0].pan_milli = 0;

        document.mix_buses[0].inputs[0].channel_routing = Some(vec![0]);
        assert!(validate_document(&document).is_err());
        document.mix_buses[0].inputs[0].channel_routing = Some(vec![0, 8]);
        assert!(validate_document(&document).is_err());
        document.mix_buses[0].inputs[0].channel_routing = Some(vec![0, 1]);
        document.mix_buses[0].inputs[0].source_id = "missing".to_owned();
        assert!(validate_document(&document).is_err());

        let mut document = mix_bus_document();
        let input = document.mix_buses[0].inputs[0].clone();
        document.mix_buses[0].inputs = vec![input; MAX_AUDIO_INTENT_BUS_INPUTS + 1];
        assert!(validate_document(&document).is_err());
    }

    #[test]
    fn route_endpoints_must_follow_signal_direction() {
        let mut document = mix_bus_document();
        document.routes[0].source_id = "app".to_owned();
        document.mix_buses[0].inputs.clear();
        validate_document(&document).unwrap();

        document.plumbs[0].direction = AudioDirection::Sink;
        assert!(validate_document(&document).is_err());
        document.plumbs[0].direction = AudioDirection::Source;

        document.plumbs[2].direction = AudioDirection::Source;
        assert!(validate_document(&document).is_err());
    }

    #[test]
    fn mix_bus_graph_rejects_cycles_and_missing_configurations() {
        let mut document = mix_bus_document();
        let second_plumb = AudioIntentPlumb {
            id: "bus-cue".to_owned(),
            name: "Cue Mix".to_owned(),
            kind: AudioIntentPlumbKind::MixBus,
            direction: AudioDirection::Bidirectional,
            matching: AudioMatchPreference::default(),
        };
        document.plumbs.push(second_plumb);
        document.mix_buses.push(AudioIntentMixBus {
            id: "bus-cue".to_owned(),
            output_format: document.mix_buses[0].output_format.clone(),
            master_gain_millidb: 0,
            master_muted: false,
            inputs: vec![AudioIntentMixBusInput {
                id: "input-main".to_owned(),
                source_id: "bus-main".to_owned(),
                gain_millidb: 0,
                pan_milli: 0,
                muted: false,
                solo: false,
                phase_invert: false,
                channel_routing: None,
            }],
        });
        document.mix_buses[0].inputs[0].source_id = "bus-cue".to_owned();
        assert!(validate_document(&document).is_err());

        document.mix_buses.pop();
        document.mix_buses[0].inputs[0].source_id = "app".to_owned();
        assert!(validate_document(&document).is_err());
    }

    #[test]
    fn channel_map_is_bounded_and_indices_are_validated() {
        let mut document = AudioIntentDocument::default();
        document.plumbs = vec![
            AudioIntentPlumb {
                id: "app".to_owned(),
                name: "App".to_owned(),
                kind: AudioIntentPlumbKind::Application,
                direction: AudioDirection::Source,
                matching: AudioMatchPreference {
                    application_id: Some("exe:c:\\app.exe".to_owned()),
                    ..AudioMatchPreference::default()
                },
            },
            AudioIntentPlumb {
                id: "sink".to_owned(),
                name: "Sink".to_owned(),
                kind: AudioIntentPlumbKind::PhysicalDevice,
                direction: AudioDirection::Sink,
                matching: AudioMatchPreference {
                    device: Some(AudioDeviceMatch {
                        stable_id: Some("device-1".to_owned()),
                        ..AudioDeviceMatch::default()
                    }),
                    ..AudioMatchPreference::default()
                },
            },
        ];
        document.routes.push(AudioIntentRoute {
            id: "route".to_owned(),
            source_id: "app".to_owned(),
            destination_id: "sink".to_owned(),
            enabled: true,
            experimental_auto_reconcile: false,
            gain_millidb: 0,
            muted: false,
            channel_map: Some(vec![1, 0]),
        });
        assert!(validate_document(&document).is_ok());
        document.routes[0].channel_map = Some(vec![]);
        assert!(validate_document(&document).is_err());
        document.routes[0].channel_map = Some(vec![0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(validate_document(&document).is_err());
        document.routes[0].channel_map = Some(vec![0, 2]);
        assert!(validate_document(&document).is_ok());
        document.routes[0].channel_map = Some(vec![0, 7]);
        assert!(validate_document(&document).is_ok());
        document.routes[0].channel_map = Some(vec![0, 8]);
        assert!(validate_document(&document).is_err());
    }

    #[test]
    fn route_gain_validation_uses_documented_bounds() {
        let mut document = AudioIntentDocument::default();
        document.plumbs = vec![
            AudioIntentPlumb {
                id: "app".to_owned(),
                name: "App".to_owned(),
                kind: AudioIntentPlumbKind::Application,
                direction: AudioDirection::Source,
                matching: AudioMatchPreference {
                    application_id: Some("exe:c:\\app.exe".to_owned()),
                    ..AudioMatchPreference::default()
                },
            },
            AudioIntentPlumb {
                id: "sink".to_owned(),
                name: "Sink".to_owned(),
                kind: AudioIntentPlumbKind::PhysicalDevice,
                direction: AudioDirection::Sink,
                matching: AudioMatchPreference {
                    device: Some(AudioDeviceMatch {
                        stable_id: Some("device-1".to_owned()),
                        ..AudioDeviceMatch::default()
                    }),
                    ..AudioMatchPreference::default()
                },
            },
        ];
        document.routes.push(AudioIntentRoute {
            id: "route-1".to_owned(),
            source_id: "app".to_owned(),
            destination_id: "sink".to_owned(),
            enabled: true,
            experimental_auto_reconcile: false,
            gain_millidb: -60_000,
            muted: false,
            channel_map: None,
        });
        assert!(validate_document(&document).is_ok());
        document.routes[0].gain_millidb = 12_000;
        assert!(validate_document(&document).is_ok());
        document.routes[0].gain_millidb = 12_001;
        assert!(validate_document(&document).is_err());
    }
}
