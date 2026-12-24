// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! SDK A4.9 / revision 9 (ABI 1.6) draft inputs.
//!
//! The default offline run uses the existing sanitized vendored
//! `credential_context` fixture from `ozma-capability/tests/fixtures/` plus a
//! small verbatim schema/prose excerpt file in this harness with source hash
//! provenance. A full external SDK checkout is consulted only when
//! `OZMA_SDK_COHERENCE` is set; there is no sibling-directory fallback.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::HarnessError;
use crate::wire::{CredentialRecord, HttpContextRecord, RouteDeclaration};

pub const SDK_REPOSITORY: &str = "ozma-sdk-coherence";
pub const SDK_SOURCE_COMMIT: &str = "1a6d8b17a5648444d4183239435e6ebd10055fe8";
pub const SDK_SOURCE_COMMIT_SUBJECT: &str = "feat(spec): draft ABI 1.6 credentials";
pub const SDK_PINNED_GITLINK: &str = "549db9beb5949d2d99e502ddca838de88d7c43fd";
pub const SDK_VECTOR_PATH: &str = "conformance/golden/capability-wire-v1.json";
pub const SDK_VECTOR_SECTION: &str = "revision_9.credential_context";
pub const SDK_VECTOR_SHA256: &str =
    "bf99aa9e2f8850806089f8a15e8022b8519d1b718bf1469b30082a2163e86d77";
pub const SDK_WIRE_SCHEMA_PATH: &str = "spec/schemas/core/capability-wire-v1.schema.json";
pub const SDK_WIRE_SCHEMA_SHA256: &str =
    "66f37abe354c8aa2dbfb577bc90024c0b7163d6a20568a1039a4eb10bc14b2b4";
pub const SDK_CAPABILITY_SCHEMA_PATH: &str =
    "spec/schemas/core/controller-capability-v1.schema.json";
pub const SDK_CAPABILITY_SCHEMA_SHA256: &str =
    "4341ca2fd1e6e675183577be884cbe64f77e72f0866c4caa3672f2d0f2559d33";
pub const SDK_PROSE_PATH: &str = "spec/prose/core/controller-capability.md";
pub const SDK_PROSE_SHA256: &str =
    "f7870041cf6d5fb09bd0ee3ad62663f35ef10ded4f6b2673741876589f4c3566";
pub const SDK_EXCERPTS_SCHEMA: &str = "org.ozma.media.sdk-revision9-excerpts/1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision9Attribution {
    pub repository: String,
    pub source_commit: String,
    pub source_commit_subject: String,
    pub vector_path: String,
    pub vector_section: String,
    pub vector_sha256: String,
    pub spec_path: String,
    pub spec_sha256: String,
    pub pinned_gitlink: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision9Case {
    pub name: String,
    pub headers: Vec<(String, String)>,
    pub query: String,
    pub expect_credentials: Vec<CredentialRecord>,
    pub expect_headers: Vec<(String, String)>,
    pub expect_query: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvalidContextCase {
    pub name: String,
    pub context: HttpContextRecord,
    pub expect: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision9Log {
    pub text: String,
    pub secrets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision9Abi {
    pub with_credentials: u16,
    pub without_credentials: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision9CredentialContext {
    pub route: RouteDeclaration,
    pub cases: Vec<Revision9Case>,
    pub valid_context: HttpContextRecord,
    pub invalid_contexts: Vec<InvalidContextCase>,
    pub log: Revision9Log,
    pub abi: Revision9Abi,
}

/// Default offline fixture: the existing vendored credential context plus its
/// attribution. `credential_context` is the `revision_9.credential_context`
/// section from the SDK golden vector.
#[derive(Debug, Clone, PartialEq)]
pub struct Revision9Fixture {
    pub comment: String,
    pub attribution: Revision9Attribution,
    pub credential_context: Revision9CredentialContext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VendoredRevision9Section {
    credential_context: Revision9CredentialContext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VendoredRevision9Doc {
    #[serde(rename = "$comment")]
    comment: String,
    attribution: Revision9Attribution,
    revision_9: VendoredRevision9Section,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SdkExcerptProvenance {
    pub repository: String,
    pub source_commit: String,
    pub source_commit_subject: String,
    pub wire_schema_path: String,
    pub wire_schema_sha256: String,
    pub capability_schema_path: String,
    pub capability_schema_sha256: String,
    pub prose_path: String,
    pub prose_sha256: String,
    pub vector_path: String,
    pub vector_sha256: String,
    pub vector_section: String,
    pub excerpt_scope: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SdkExcerpts {
    #[serde(rename = "$comment")]
    pub comment: String,
    pub schema: String,
    pub provenance: SdkExcerptProvenance,
    pub wire_schema: Value,
    pub capability_credential_declaration: Value,
    pub prose_revision9: String,
}

/// Parsed content from an explicitly selected external SDK checkout.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalSdkSnapshot {
    pub credential_context: Revision9CredentialContext,
    pub wire_schema: Value,
    pub capability_credential_declaration: Value,
    pub prose_revision9: String,
}

fn require_eq(actual: &str, expected: &str, field: &str) -> Result<(), HarnessError> {
    if actual == expected {
        Ok(())
    } else {
        Err(HarnessError::new(format!(
            "SDK provenance {field}: expected {expected:?}, got {actual:?}"
        )))
    }
}

fn validate_attribution(attribution: &Revision9Attribution) -> Result<(), HarnessError> {
    require_eq(&attribution.repository, SDK_REPOSITORY, "repository")?;
    require_eq(
        &attribution.source_commit,
        SDK_SOURCE_COMMIT,
        "source_commit",
    )?;
    require_eq(
        &attribution.source_commit_subject,
        SDK_SOURCE_COMMIT_SUBJECT,
        "source_commit_subject",
    )?;
    require_eq(&attribution.vector_path, SDK_VECTOR_PATH, "vector_path")?;
    require_eq(
        &attribution.vector_section,
        SDK_VECTOR_SECTION,
        "vector_section",
    )?;
    require_eq(
        &attribution.vector_sha256,
        SDK_VECTOR_SHA256,
        "vector_sha256",
    )?;
    require_eq(&attribution.spec_path, SDK_PROSE_PATH, "spec_path")?;
    require_eq(&attribution.spec_sha256, SDK_PROSE_SHA256, "spec_sha256")?;
    require_eq(
        &attribution.pinned_gitlink,
        SDK_PINNED_GITLINK,
        "pinned_gitlink",
    )?;
    Ok(())
}

fn validate_excerpt_provenance(provenance: &SdkExcerptProvenance) -> Result<(), HarnessError> {
    require_eq(&provenance.repository, SDK_REPOSITORY, "repository")?;
    require_eq(
        &provenance.source_commit,
        SDK_SOURCE_COMMIT,
        "source_commit",
    )?;
    require_eq(
        &provenance.source_commit_subject,
        SDK_SOURCE_COMMIT_SUBJECT,
        "source_commit_subject",
    )?;
    require_eq(
        &provenance.wire_schema_path,
        SDK_WIRE_SCHEMA_PATH,
        "wire_schema_path",
    )?;
    require_eq(
        &provenance.wire_schema_sha256,
        SDK_WIRE_SCHEMA_SHA256,
        "wire_schema_sha256",
    )?;
    require_eq(
        &provenance.capability_schema_path,
        SDK_CAPABILITY_SCHEMA_PATH,
        "capability_schema_path",
    )?;
    require_eq(
        &provenance.capability_schema_sha256,
        SDK_CAPABILITY_SCHEMA_SHA256,
        "capability_schema_sha256",
    )?;
    require_eq(&provenance.prose_path, SDK_PROSE_PATH, "prose_path")?;
    require_eq(&provenance.prose_sha256, SDK_PROSE_SHA256, "prose_sha256")?;
    require_eq(&provenance.vector_path, SDK_VECTOR_PATH, "vector_path")?;
    require_eq(
        &provenance.vector_sha256,
        SDK_VECTOR_SHA256,
        "vector_sha256",
    )?;
    require_eq(
        &provenance.vector_section,
        SDK_VECTOR_SECTION,
        "vector_section",
    )?;
    if provenance.excerpt_scope.trim().is_empty() {
        return Err(HarnessError::new("SDK excerpt provenance has no scope"));
    }
    Ok(())
}

impl Revision9Fixture {
    /// Read the existing vendored `credential_context` fixture required for a
    /// default offline run. Missing or drifted fixtures are hard errors.
    pub fn load() -> Result<Self, HarnessError> {
        let path = crate::fixture::vendored_sdk_revision9_path();
        let doc: VendoredRevision9Doc = crate::fixture::parse_json_file(&path)?;
        validate_attribution(&doc.attribution)?;
        Ok(Self {
            comment: doc.comment,
            attribution: doc.attribution,
            credential_context: doc.revision_9.credential_context,
        })
    }
}

/// Read the minimal local SDK schema/prose excerpts with hash provenance.
pub fn load_excerpts() -> Result<SdkExcerpts, HarnessError> {
    let path = crate::fixture::sdk_excerpts_path();
    let excerpts: SdkExcerpts = crate::fixture::parse_json_file(&path)?;
    require_eq(&excerpts.schema, SDK_EXCERPTS_SCHEMA, "excerpts schema")?;
    validate_excerpt_provenance(&excerpts.provenance)?;
    Ok(excerpts)
}

pub fn load_wire_schema() -> Result<Value, HarnessError> {
    Ok(load_excerpts()?.wire_schema)
}

pub fn load_capability_schema() -> Result<Value, HarnessError> {
    let excerpts = load_excerpts()?;
    Ok(json!({
        "$defs": {
            "credential_declaration": excerpts.capability_credential_declaration
        }
    }))
}

pub fn load_prose_excerpt() -> Result<String, HarnessError> {
    Ok(load_excerpts()?.prose_revision9)
}

fn find_credential_declaration(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties| properties.contains_key("sources"))
            {
                return Some(value);
            }
            map.values().find_map(find_credential_declaration)
        }
        Value::Array(items) => items.iter().find_map(find_credential_declaration),
        _ => None,
    }
}

fn extract_revision9_prose(prose: &str) -> Option<String> {
    let start = prose.find("## Revision 9")?;
    let tail = &prose[start..];
    let end = tail
        .find("## Pending joint review")
        .map(|offset| start + offset)
        .unwrap_or(prose.len());
    Some(prose[start..end].trim().to_string())
}

/// Load the complete required excerpts from an explicitly selected external
/// SDK checkout. Returns an error if the checkout or any required section is
/// missing or malformed; callers must only invoke this when the environment
/// gate is set.
pub fn load_external_sdk_snapshot(root: &Path) -> Result<ExternalSdkSnapshot, HarnessError> {
    let golden: Value = crate::fixture::parse_json_file(&root.join(SDK_VECTOR_PATH))?;
    let section = golden
        .get("revision_9")
        .and_then(|revision| revision.get("credential_context"))
        .cloned()
        .ok_or_else(|| {
            HarnessError::new(format!(
                "external SDK {} has no {SDK_VECTOR_SECTION}",
                root.display()
            ))
        })?;
    let credential_context: Revision9CredentialContext =
        serde_json::from_value(section).map_err(HarnessError::from)?;

    let wire_doc: Value = crate::fixture::parse_json_file(&root.join(SDK_WIRE_SCHEMA_PATH))?;
    let credential = wire_doc
        .pointer("/$defs/credential")
        .cloned()
        .ok_or_else(|| HarnessError::new("external SDK wire schema has no $defs.credential"))?;
    let http_context = wire_doc
        .pointer("/$defs/httpContext")
        .cloned()
        .ok_or_else(|| HarnessError::new("external SDK wire schema has no $defs.httpContext"))?;
    let wire_schema = json!({
        "$defs": {
            "credential": credential,
            "httpContext": http_context
        }
    });

    let capability_doc: Value =
        crate::fixture::parse_json_file(&root.join(SDK_CAPABILITY_SCHEMA_PATH))?;
    let capability_credential_declaration = find_credential_declaration(&capability_doc)
        .cloned()
        .ok_or_else(|| {
        HarnessError::new("external SDK capability schema has no route credential declaration")
    })?;

    let prose = crate::fixture::read_text(&root.join(SDK_PROSE_PATH))?;
    let prose_revision9 = extract_revision9_prose(&prose)
        .ok_or_else(|| HarnessError::new("external SDK prose has no Revision 9 section"))?;

    Ok(ExternalSdkSnapshot {
        credential_context,
        wire_schema,
        capability_credential_declaration,
        prose_revision9,
    })
}
