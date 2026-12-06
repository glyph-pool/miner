//! Provider-pool WebSocket compatibility surface.
//!
//! The wire contract is recovered from the provider client's Go binary
//! (`/home/alez/decomp/jetski/REPORT.md`, sections 4 and 5) and its DWARF
//! struct layouts. Nothing here contacts a live provider: the session only
//! speaks to the URL it is given, and the tests use an in-process WebSocket
//! server.
//!
//! Covered surfaces:
//!
//! * [`protocol`] — exact JSON envelopes and field names for authenticate,
//!   task, task stream, keepalive, worker, solution submit and ANT tunnel.
//! * [`task`] — task binding/job key, seed window and solution request fields.
//! * [`cadence`] — the recovered timers, solution retry curve, expiry and
//!   backlog token bucket.
//! * [`reconnect`] — primary/fallback state machine, backoff and probe jitter.
//! * [`client`] — a single-session WebSocket client with liveness handling.
//!
//! Unresolved points are explicitly not claimed: `TaskRequest` type 9 is
//! inferred from response pairing, and the exact `attempts < 128` semantics in
//! the provider's flush loop are not modelled. No provider token, endpoint or
//! fallback host is embedded here.

pub mod cadence;
pub mod client;
pub mod protocol;
pub mod reconnect;
pub mod task;

/// The provider's protocol version is zero for every outbound message in the
/// recovered build.
pub const MESSAGE_VERSION: i64 = 0;

/// Client version string sent in `AuthenticateRequest.Version`.
pub const CLIENT_VERSION: &str = "4.5";

/// Capabilities advertised by the recovered client, in order.
pub const AUTH_CAPABILITIES: [&str; 2] = ["ant-pool-tunnel-v1", "ant-work-refresh-v1"];

/// The only ANT trainer transport the recovered client accepts.
pub const ANT_POOL_TUNNEL_TRANSPORT: &str = "pool-tunnel-v1";

/// Work-refresh capability a trainer hello must offer.
pub const ANT_WORK_REFRESH_CAPABILITY: &str = "ant-work-refresh-v1";

pub use client::JetskiSession;
pub use protocol::{
    AntSolutionReceipt, AntTrainerConfig, AntTunnelRequest, AntTunnelResponse, AuthenticateRequest,
    AuthenticateResponse, Envelope, KeepAliveRequest, ServerMessage, SolutionSubmitRequest,
    SolutionSubmitResponse, TaskRequest, TaskResponse, TaskStream, WorkerRequest, WorkerResponse,
};
pub use reconnect::{ReconnectPolicy, ReconnectState, SessionResult};
pub use task::{TaskBinding, TaskError, TaskWindow};
