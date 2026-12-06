//! QLI local HTTP API (`LocalApiService`) for custom runners.
//!
//! The client exposes `127.0.0.1:<random>` with JSON camelCase routes and an
//! optional `tmp/qli-local-api.json` discovery file. This module implements
//! the recovered routing, limits and status codes; pool round trips sit behind
//! [`server::LocalApiBackend`] so the protocol surface is testable without a
//! provider connection.
//!
//! Routes implemented (report §11):
//!
//! * `GET /api/v1/mining/context`
//! * `GET /api/v1/mining/seed`
//! * `GET /api/v1/mining/anchor/fresh`
//! * `GET /api/v1/mining/anchors`
//! * `GET /api/v1/mining/taskdata?anchorTick=`
//! * `GET /api/v1/addresses/<pubkeyHex>`
//! * `POST /api/v1/tree`
//! * `POST /api/v1/tree/template/<guid>/complaint`
//! * `GET /api/v1/tree/templates`
//! * `GET /api/v1/tree/template/<id>`
//! * `GET /api/v1/tree/<jobId>`
//!
//! Limits: 32 chains and 1 MiB per POST; submit 30 s, status 10 s.
//! The pool-proxied `/api/v1/pool/tree/*` routes are outside this slice.

pub mod dto;
pub mod server;

pub use dto::*;
pub use server::{
    DISCOVERY_FILE, Enablement, LOCALAPI_FLAG, LocalApiBackend, LocalApiFuture, LocalApiReply,
    LocalApiRequest, LocalApiServer, LocalApiTimeouts, MAX_BODY_BYTES, MAX_CHAINS, enablement,
    publish_discovery, publish_discovery_now,
};
