//! GPP/1 wire core: canonical MessagePack, envelopes, typed payloads,
//! identifiers, typed errors, and task artifact decoding.
//!
//! Canonical encoding is defined by the published fixtures: shortest integer
//! widths, map keys sorted by UTF-8 bytes, `bin` for byte fields, and no
//! floats, ext types, negative integers, duplicate keys, or trailing bytes.

pub mod artifact;
pub mod codec;
pub mod error;
pub mod message;

mod ids;
mod validate;

pub use artifact::{ArtifactSource, TaskArtifact, decode_task_artifact};
pub use codec::{
    DEFAULT_LIMITS, MessagePackLimits, decode_message_pack, encode_message_pack, scan_message_pack,
};
pub use error::{Category, DetailValue, Error, ErrorDetail};
pub use ids::{is_ulid, is_uuid_v7, new_ulid, new_uuid_v7};
pub use message::{
    ACCOUNTING_MODES, Algorithm, Anchor, Auth, CLIENT_NAME, Close, Credit, Difficulty,
    EPOCH_PHASES, Envelope, Epoch, Hashrate, HashrateDevice, HashrateShares, Heartbeat, Hello, Job,
    JobCancel, Limits, MAX_FRAME_BYTES, MESSAGE_TYPES, MinerDetails, MinerDetailsShares,
    NonceRange, PARENT_ANN_BYTES, PROTOCOL_VERSION, Parent, Ping, Pong, SUBPROTOCOL, Share,
    ShareHashrate, SharePayload, Stats, Task, Thresholds, Verdict, WALK_ARMS_MAX, WALK_K_MAX,
    WALK_L_MAX, WALK_L_MIN, WALK_LINKS, WALK_STEPS, Walk, WalkArm, Welcome, decode_envelope,
    decode_payload, encode_envelope, is_message_type, message_type,
};
