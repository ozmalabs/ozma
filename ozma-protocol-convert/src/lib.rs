// SPDX-License-Identifier: AGPL-3.0-only
//! Shared control-channel codec and domain/protobuf conversions for Ozma.
//!
//! This crate sits between the hand-written domain model in `ozma-protocol`
//! and the generated `ozma.v1` types in `ozma-protocol-proto`. It deliberately
//! lives outside both: the SDK and its generated crate must not depend on AGPL
//! code, and the domain crate must not depend on the generated crate.
//!
//! The control channel handshake (`Hello`/`HelloAck`) is always JSON. After
//! `HelloAck` both peers use [`codec::encode`] and [`codec::decode`] with the
//! format selected by `HelloAck.wire_format`.
//!
//! See [`convert`] for the documented lossy projections (the prepared-session
//! view, `HelloAck` display profiles, and the missing proto `Ended` event).

pub mod codec;
pub mod convert;

pub use codec::{decode, encode, is_handshake, HANDSHAKE_JSON};
pub use convert::{
    api_error_from_proto, api_error_to_proto, control_message_from_proto, control_message_to_proto,
    display_capabilities_from_proto, display_capabilities_to_proto, display_event_from_proto,
    display_event_to_proto, hello_ack_from_proto, hello_ack_to_proto, hello_from_proto,
    hello_to_proto, input_event_from_proto, input_event_to_proto, scene_commit_from_proto,
    scene_commit_to_proto, session_event_from_proto, session_event_to_proto, session_from_proto,
    session_to_proto,
};
