//! Loopback ASCII trainer-control protocol (QLI client ↔ trainer).
//!
//! Recovered from `TcpTrainerConnector.cs` (report §7 and §12) and the Jetski
//! client for the dial deadline and reconnect schedule. The QLI client opens
//! one TCP connection per command on `127.0.0.1:31111` (CPU) / `:31112` (GPU):
//!
//! | command | framing | reply |
//! |---|---|---|
//! | `change<identity>` | no newline | none |
//! | `gflush` | no newline | none |
//! | `utick<tick>` | no newline | none |
//! | `reseed<64 hex>` | no newline | none; verify via `rqstat` |
//! | `rqstat` | no newline | up to 2048 B `WorkerStats` JSON |
//! | `getalg\n` | newline | `alg pop=N neigh=N lut=N` |
//! | `updpar<HEX>\n` | newline, hex | `OK` |
//! | `updinf<HEX>\n` | newline, hex | `OK` |
//! | `extree<HEX>\n` | newline, hex | `OK` |
//! | `cantre<HEX>\n` | newline, hex | `OK` |
//! | `updcfg<HEX>\n` | newline, hex | `OK` |
//!
//! Hex payloads are uppercase (`Convert.ToHexString`). Mutating commands must
//! answer `OK` or the client replays them; a bad payload answers `ERR:par`
//! (or `ERR:mode` for an invalid trimode mode).
//!
//! This module also carries the recovered watchdog timing and the reconnect
//! backoff used by the Jetski client.

use crate::qli_compat::report::WorkerStats;
use crate::qli_compat::{AnnParams, TrainerType};
use crate::qli_compat::{
    LEGACY_ROOT_LUT_BYTES, TRIMODE_SHIFT_CAP, UPDINF_FRAME_BYTES, ann_bytes_for_epoch,
};
use anyhow::{Context, Result, bail};
use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

/// Largest control frame accepted by the server (hex payloads double in size).
pub const MAX_CONTROL_FRAME_BYTES: usize = 1 << 20;

/// Commands whose line ends at connection close instead of `\n`.
const NAME_CHANGE: &str = "change";
const NAME_GFLUSH: &str = "gflush";
const NAME_UTICK: &str = "utick";
const NAME_RESEED: &str = "reseed";
const NAME_RQSTAT: &str = "rqstat";
const NAME_GETALG: &str = "getalg";
const NAME_UPDPAR: &str = "updpar";
const NAME_UPDINF: &str = "updinf";
const NAME_EXTREE: &str = "extree";
const NAME_CANTRE: &str = "cantre";
const NAME_UPDCFG: &str = "updcfg";

const COMMAND_NAMES: [&str; 11] = [
    NAME_CHANGE,
    NAME_GFLUSH,
    NAME_UTICK,
    NAME_RESEED,
    NAME_RQSTAT,
    NAME_GETALG,
    NAME_UPDPAR,
    NAME_UPDINF,
    NAME_EXTREE,
    NAME_CANTRE,
    NAME_UPDCFG,
];

/// Timeouts recovered from the client and the evidence in both reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlTimeouts {
    /// Connect deadline. `IsResponsive` and the alg probe use 2 s / 1.5 s; the
    /// Jetski client dials with 2 s.
    pub connect: Duration,
    pub write: Duration,
    /// Read deadline for `OK` / `rqstat` lines.
    pub read: Duration,
    /// `getalg` probe deadline (`TryProbeAlgParams`, 1500 ms).
    pub probe: Duration,
    /// Delay before verifying `reseed` through `rqstat` (`ReseedToStatsDelayMs`).
    pub reseed_delay: Duration,
    /// Quiet period after which a non-newline command is complete.
    pub idle_frame: Duration,
}

impl Default for ControlTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(2),
            write: Duration::from_secs(2),
            read: Duration::from_secs(2),
            probe: Duration::from_millis(1500),
            reseed_delay: Duration::from_millis(500),
            idle_frame: Duration::from_millis(25),
        }
    }
}

/// Watchdog, restart and backoff policy.
///
/// Timings are the client's (`ProcessManager`, `WorkerRunner`) and the Jetski
/// reconnect schedule (`5/10/20/30 s`, stable after 60 s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogPolicy {
    pub watchdog_interval: Duration,
    pub health_interval: Duration,
    pub health_startup_grace: Duration,
    pub stale_output: Duration,
    pub sigint_grace: Duration,
    pub reconnect_backoff: [Duration; 4],
    pub stable_reset_after: Duration,
    /// `_updateFailCount > 3` gives up until the next restart.
    pub max_control_failures: u32,
}

impl Default for WatchdogPolicy {
    fn default() -> Self {
        Self {
            watchdog_interval: Duration::from_secs(2),
            health_interval: Duration::from_secs(30),
            health_startup_grace: Duration::from_secs(120),
            stale_output: Duration::from_secs(90),
            sigint_grace: Duration::from_secs(15),
            reconnect_backoff: [
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(20),
                Duration::from_secs(30),
            ],
            stable_reset_after: Duration::from_secs(60),
            max_control_failures: 3,
        }
    }
}

impl WatchdogPolicy {
    /// Reconnect delay for a zero-based attempt, capped at the last step.
    pub fn restart_delay(&self, attempt: u32) -> Duration {
        let index = (attempt as usize).min(self.reconnect_backoff.len() - 1);
        self.reconnect_backoff[index]
    }

    /// True after the fourth consecutive control failure (the client checks
    /// `failCount > 3` before sending).
    pub fn control_given_up(&self, failures: u32) -> bool {
        failures > self.max_control_failures
    }

    /// True when the recorded output gap plus control reachability require a
    /// restart, matching the WorkerRunner health probe.
    pub fn should_restart(
        &self,
        since_start: Duration,
        since_output: Duration,
        control_responsive: bool,
    ) -> bool {
        since_start >= self.health_startup_grace
            && since_output >= self.stale_output
            && !control_responsive
    }
}

/// Server-visible command with decoded payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedCommand {
    Change(String),
    Gflush,
    Utick(u64),
    Reseed([u8; 32]),
    Rqstat,
    GetAlg,
    /// `u64 LE parentId | initLut`.
    UpdPar(Vec<u8>),
    /// Exactly 128 bytes: seed | pubkey | anchor digest | magic.
    UpdInf([u8; UPDINF_FRAME_BYTES]),
    /// `u64 tailParentId | digest[32] | u32 tick | tailAnn | u64 shift |
    /// u32 error | u32 nonceCount | nonce[32]*`.
    Extree(Vec<u8>),
    Cantre([u8; 32]),
    /// `u32 K | u32 L [| u32 mode]`.
    UpdCfg(Vec<u8>),
}

impl ParsedCommand {
    /// Commands the client sends without a trailing newline.
    pub fn is_line_terminated(&self) -> bool {
        matches!(
            self,
            Self::GetAlg
                | Self::UpdPar(_)
                | Self::UpdInf(_)
                | Self::Extree(_)
                | Self::Cantre(_)
                | Self::UpdCfg(_)
        )
    }
}

/// Parse failures that map to `ERR:*` replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlError {
    /// `ERR:par` — bad hex, length or payload layout.
    Param,
    /// `ERR:mode` — `updcfg` mode outside 1..=3.
    Mode,
    /// `ERR:cmd` — unknown command.
    Command,
}

impl ControlError {
    pub fn line(self) -> &'static str {
        match self {
            Self::Param => "ERR:par",
            Self::Mode => "ERR:mode",
            Self::Command => "ERR:cmd",
        }
    }
}

impl fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.line())
    }
}

impl std::error::Error for ControlError {}

/// Result of parsing one buffered frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseFrame {
    Complete(ParsedCommand),
    Incomplete,
}

/// Parse one command from the start of `bytes`.
///
/// `eof` allows line-terminated commands to complete without their newline;
/// the server uses it after the peer closes. A trailing `\r` is tolerated.
pub fn parse_frame(bytes: &[u8], eof: bool) -> Result<ParseFrame, ControlError> {
    if bytes.is_empty() {
        return Ok(ParseFrame::Incomplete);
    }
    let lowered = bytes.to_ascii_lowercase();
    if !eof
        && lowered.iter().all(u8::is_ascii_alphabetic)
        && COMMAND_NAMES
            .iter()
            .any(|name| name.as_bytes().starts_with(&lowered))
        && !COMMAND_NAMES
            .iter()
            .any(|name| name.as_bytes() == lowered.as_slice())
    {
        return Ok(ParseFrame::Incomplete);
    }

    let had_newline = bytes.contains(&b'\n');
    let line_end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(bytes.len());
    let mut line = &bytes[..line_end];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    if line.is_empty() {
        return Ok(ParseFrame::Incomplete);
    }

    if let Some(rest) = strip_ci(line, NAME_CHANGE) {
        if rest.is_empty() {
            return Ok(ParseFrame::Incomplete);
        }
        let identity = std::str::from_utf8(rest)
            .map_err(|_| ControlError::Param)?
            .trim()
            .to_string();
        if identity.is_empty() || identity.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(ControlError::Param);
        }
        return Ok(ParseFrame::Complete(ParsedCommand::Change(identity)));
    }
    if line.eq_ignore_ascii_case(NAME_GFLUSH.as_bytes()) {
        return Ok(ParseFrame::Complete(ParsedCommand::Gflush));
    }
    if let Some(rest) = strip_ci(line, NAME_UTICK) {
        if rest.is_empty() {
            return Ok(ParseFrame::Incomplete);
        }
        if !rest.iter().all(u8::is_ascii_digit) {
            return Err(ControlError::Param);
        }
        let tick = std::str::from_utf8(rest)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(ControlError::Param)?;
        return Ok(ParseFrame::Complete(ParsedCommand::Utick(tick)));
    }
    if let Some(rest) = strip_ci(line, NAME_RESEED) {
        if rest.len() < 64 && !eof {
            if rest.iter().all(|byte| byte.is_ascii_hexdigit()) {
                return Ok(ParseFrame::Incomplete);
            }
            return Err(ControlError::Param);
        }
        let seed = decode_hex_exact::<32>(rest)?;
        return Ok(ParseFrame::Complete(ParsedCommand::Reseed(seed)));
    }
    if line.eq_ignore_ascii_case(NAME_RQSTAT.as_bytes()) {
        return Ok(ParseFrame::Complete(ParsedCommand::Rqstat));
    }

    if !had_newline && !eof {
        // Remaining commands are line terminated.
        return Ok(ParseFrame::Incomplete);
    }
    if line.eq_ignore_ascii_case(NAME_GETALG.as_bytes()) {
        return Ok(ParseFrame::Complete(ParsedCommand::GetAlg));
    }
    if let Some(rest) = strip_ci(line, NAME_UPDINF) {
        let frame = decode_hex_exact::<UPDINF_FRAME_BYTES>(rest)?;
        return Ok(ParseFrame::Complete(ParsedCommand::UpdInf(frame)));
    }
    if let Some(rest) = strip_ci(line, NAME_UPDPAR) {
        let payload = decode_hex(rest)?;
        if payload.len() < 8 {
            return Err(ControlError::Param);
        }
        return Ok(ParseFrame::Complete(ParsedCommand::UpdPar(payload)));
    }
    if let Some(rest) = strip_ci(line, NAME_EXTREE) {
        let payload = decode_hex(rest)?;
        if payload.len() < 60 {
            return Err(ControlError::Param);
        }
        return Ok(ParseFrame::Complete(ParsedCommand::Extree(payload)));
    }
    if let Some(rest) = strip_ci(line, NAME_CANTRE) {
        let pubkey = decode_hex_exact::<32>(rest)?;
        return Ok(ParseFrame::Complete(ParsedCommand::Cantre(pubkey)));
    }
    if let Some(rest) = strip_ci(line, NAME_UPDCFG) {
        let payload = decode_hex(rest)?;
        match payload.len() {
            8 => {}
            12 => {
                let mode = u32::from_le_bytes(payload[8..12].try_into().unwrap());
                if !(1..=3).contains(&mode) {
                    return Err(ControlError::Mode);
                }
            }
            _ => return Err(ControlError::Param),
        }
        return Ok(ParseFrame::Complete(ParsedCommand::UpdCfg(payload)));
    }
    Err(ControlError::Command)
}

fn strip_ci<'a>(bytes: &'a [u8], prefix: &str) -> Option<&'a [u8]> {
    let prefix = prefix.as_bytes();
    if bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&bytes[prefix.len()..])
    } else {
        None
    }
}

fn decode_hex(bytes: &[u8]) -> Result<Vec<u8>, ControlError> {
    if bytes.len() % 2 != 0 {
        return Err(ControlError::Param);
    }
    hex::decode(bytes).map_err(|_| ControlError::Param)
}

fn decode_hex_exact<const N: usize>(bytes: &[u8]) -> Result<[u8; N], ControlError> {
    let decoded = decode_hex(bytes)?;
    decoded.try_into().map_err(|_| ControlError::Param)
}

/// A command to send. [`WireCommand::bytes`] produces the exact QLI framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireCommand {
    Change(String),
    Gflush,
    Utick(u64),
    Reseed([u8; 32]),
    Rqstat,
    GetAlg,
    UpdPar(Vec<u8>),
    UpdInf([u8; UPDINF_FRAME_BYTES]),
    Extree(Vec<u8>),
    Cantre([u8; 32]),
    UpdCfg(Vec<u8>),
}

impl WireCommand {
    /// Exact ASCII bytes the client writes, including the newline rule and
    /// uppercase hex.
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Change(identity) => format!("{NAME_CHANGE}{identity}").into_bytes(),
            Self::Gflush => NAME_GFLUSH.as_bytes().to_vec(),
            Self::Utick(tick) => format!("{NAME_UTICK}{tick}").into_bytes(),
            Self::Reseed(seed) => format!("{NAME_RESEED}{}", hex::encode_upper(seed)).into_bytes(),
            Self::Rqstat => NAME_RQSTAT.as_bytes().to_vec(),
            Self::GetAlg => format!("{NAME_GETALG}\n").into_bytes(),
            Self::UpdPar(payload) => hex_line(NAME_UPDPAR, payload),
            Self::UpdInf(frame) => hex_line(NAME_UPDINF, frame),
            Self::Extree(payload) => hex_line(NAME_EXTREE, payload),
            Self::Cantre(pubkey) => hex_line(NAME_CANTRE, pubkey),
            Self::UpdCfg(payload) => hex_line(NAME_UPDCFG, payload),
        }
    }
}

fn hex_line(command: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = String::with_capacity(command.len() + payload.len() * 2 + 1);
    out.push_str(command);
    out.push_str(&hex::encode_upper(payload));
    out.push('\n');
    out.into_bytes()
}

/// Build a legacy `updpar` payload: `u64 LE parentId | initLut`.
pub fn updpar_legacy(parent_id: u64, init_lut: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + init_lut.len());
    payload.extend_from_slice(&parent_id.to_le_bytes());
    payload.extend_from_slice(init_lut);
    payload
}

/// Root legacy parent: `parentId = 0`, 1728 zero bytes.
pub fn root_legacy_payload() -> Vec<u8> {
    updpar_legacy(0, &vec![0u8; LEGACY_ROOT_LUT_BYTES])
}

/// Build a trimode `updpar`: `u64 LE parentId | ANN | u64 LE shift`.
///
/// Shift must be `<= 168` (`AntColonyShiftCap`); the miner answers `ERR:par`
/// above it. When `expected_ann_bytes` is known (from `getalg`) the ANN length
/// must match it.
pub fn updpar_trimode(
    parent_id: u64,
    ann: &[u8],
    shift: u64,
    expected_ann_bytes: Option<usize>,
) -> Result<Vec<u8>> {
    if ann.is_empty() {
        bail!("trimode updpar ANN must be non-empty");
    }
    if let Some(expected) = expected_ann_bytes {
        if ann.len() != expected {
            bail!(
                "trimode updpar ANN is {} B but the miner reported {expected} B",
                ann.len()
            );
        }
    }
    if shift > TRIMODE_SHIFT_CAP {
        bail!("trimode shift must be <= {TRIMODE_SHIFT_CAP}");
    }
    let mut payload = Vec::with_capacity(8 + ann.len() + 8);
    payload.extend_from_slice(&parent_id.to_le_bytes());
    payload.extend_from_slice(ann);
    payload.extend_from_slice(&shift.to_le_bytes());
    Ok(payload)
}

/// Root trimode parent: `parentId = 0`, `ann_bytes` zero bytes, given shift.
pub fn root_trimode_payload(ann_bytes: usize, shift: u64) -> Result<Vec<u8>> {
    let ann = vec![0u8; ann_bytes];
    updpar_trimode(0, &ann, shift, None)
}

/// Build the 128-byte `updinf` frame.
pub fn updinf_frame(
    mining_seed: [u8; 32],
    public_key: [u8; 32],
    anchor_tick_digest: [u8; 32],
    magic: [u8; 32],
) -> [u8; UPDINF_FRAME_BYTES] {
    let mut frame = [0u8; UPDINF_FRAME_BYTES];
    frame[0..32].copy_from_slice(&mining_seed);
    frame[32..64].copy_from_slice(&public_key);
    frame[64..96].copy_from_slice(&anchor_tick_digest);
    frame[96..128].copy_from_slice(&magic);
    frame
}

/// Inputs of the `extree` payload.
#[derive(Debug, Clone)]
pub struct ExtreePayload<'a> {
    pub tail_parent_id: u64,
    pub anchor_tick_digest: [u8; 32],
    pub anchor_tick: u32,
    pub tail_ann: &'a [u8],
    pub tail_shift: u64,
    pub tail_error: u32,
    pub template_nonces: &'a [[u8; 32]],
}

/// Encode `extree`. When `expected_ann_bytes` is known the tail ANN must match.
pub fn extree_payload(
    payload: &ExtreePayload<'_>,
    expected_ann_bytes: Option<usize>,
) -> Result<Vec<u8>> {
    if let Some(expected) = expected_ann_bytes {
        if payload.tail_ann.len() != expected {
            bail!(
                "extree tail ANN is {} B but the miner reported {expected} B",
                payload.tail_ann.len()
            );
        }
    }
    if payload.template_nonces.len() > u32::MAX as usize {
        bail!("too many template nonces");
    }
    let mut out =
        Vec::with_capacity(44 + payload.tail_ann.len() + 16 + payload.template_nonces.len() * 32);
    out.extend_from_slice(&payload.tail_parent_id.to_le_bytes());
    out.extend_from_slice(&payload.anchor_tick_digest);
    out.extend_from_slice(&payload.anchor_tick.to_le_bytes());
    out.extend_from_slice(payload.tail_ann);
    out.extend_from_slice(&payload.tail_shift.to_le_bytes());
    out.extend_from_slice(&payload.tail_error.to_le_bytes());
    out.extend_from_slice(&(payload.template_nonces.len() as u32).to_le_bytes());
    for nonce in payload.template_nonces {
        out.extend_from_slice(nonce);
    }
    Ok(out)
}

/// Decoded `extree` payload. `ann_bytes` must be the length the miner expects
/// (probed via `getalg`, else [`ann_bytes_for_epoch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtreeFrame {
    pub tail_parent_id: u64,
    pub anchor_tick_digest: [u8; 32],
    pub anchor_tick: u32,
    pub tail_ann: Vec<u8>,
    pub tail_shift: u64,
    pub tail_error: u32,
    pub template_nonces: Vec<[u8; 32]>,
}

/// Decode a raw `extree` payload using a known ANN length.
///
/// Returns `None` when the length arithmetic does not fit; `extree` semantics
/// (`tailParentId = 0`, how the worker combines the template) are `UNRESOLVED`
/// in the report and are not interpreted here.
pub fn decode_extree(payload: &[u8], ann_bytes: usize) -> Option<ExtreeFrame> {
    let fixed = 44usize.checked_add(ann_bytes)?.checked_add(16)?;
    if payload.len() < fixed {
        return None;
    }
    let count_offset = 44 + ann_bytes + 12;
    let count_bytes: [u8; 4] = payload
        .get(count_offset..count_offset + 4)?
        .try_into()
        .ok()?;
    let nonce_count = u32::from_le_bytes(count_bytes) as usize;
    let expected_len = fixed.checked_add(nonce_count.checked_mul(32)?)?;
    if payload.len() != expected_len {
        return None;
    }
    let mut tail_ann = Vec::with_capacity(ann_bytes);
    tail_ann.extend_from_slice(payload.get(44..44 + ann_bytes)?);
    let mut nonces = Vec::with_capacity(nonce_count);
    let mut offset = fixed;
    for _ in 0..nonce_count {
        nonces.push(payload.get(offset..offset + 32)?.try_into().ok()?);
        offset += 32;
    }
    Some(ExtreeFrame {
        tail_parent_id: u64::from_le_bytes(payload.get(0..8)?.try_into().ok()?),
        anchor_tick_digest: payload.get(8..40)?.try_into().ok()?,
        anchor_tick: u32::from_le_bytes(payload.get(40..44)?.try_into().ok()?),
        tail_ann,
        tail_shift: u64::from_le_bytes(
            payload
                .get(44 + ann_bytes..52 + ann_bytes)?
                .try_into()
                .ok()?,
        ),
        tail_error: u32::from_le_bytes(
            payload
                .get(52 + ann_bytes..56 + ann_bytes)?
                .try_into()
                .ok()?,
        ),
        template_nonces: nonces,
    })
}

/// Build `updcfg`: `u32 LE K | u32 LE L [| u32 LE mode]`.
pub fn updcfg_payload(k: u32, l: u32, mode: Option<u32>) -> Result<Vec<u8>> {
    if let Some(mode) = mode {
        if !(1..=3).contains(&mode) {
            bail!("trimode mode must be 1 (start), 2 (wiring) or 3 (lut)");
        }
    }
    let mut payload = Vec::with_capacity(if mode.is_some() { 12 } else { 8 });
    payload.extend_from_slice(&k.to_le_bytes());
    payload.extend_from_slice(&l.to_le_bytes());
    if let Some(mode) = mode {
        payload.extend_from_slice(&mode.to_le_bytes());
    }
    Ok(payload)
}

/// Server reply for one parsed command.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlReply {
    /// The client does not read a reply for this command.
    None,
    Ok,
    Error(ControlError),
    GetAlg(AnnParams),
    Stats(WorkerStats),
    /// Pre-encoded bytes (must include any newline).
    Raw(Vec<u8>),
}

/// Trainer side of the control protocol.
pub trait TrainerControlHandler: Send + Sync + 'static {
    fn handle(&self, command: ParsedCommand) -> ControlReply;
}

/// Minimal TCP server hosting [`TrainerControlHandler`].
pub struct ControlServer {
    listener: TcpListener,
}

impl ControlServer {
    pub async fn bind(port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        Ok(Self { listener })
    }

    pub async fn bind_for(trainer_type: TrainerType) -> io::Result<Self> {
        Self::bind(trainer_type.control_port()).await
    }

    pub fn local_port(&self) -> io::Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    /// Serve until the listener errors or the task is cancelled.
    pub async fn serve<H: TrainerControlHandler>(self, handler: Arc<H>) -> io::Result<()> {
        loop {
            let (stream, _) = self.listener.accept().await?;
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let _ = serve_connection(stream, handler, ControlTimeouts::default()).await;
            });
        }
    }
}

async fn serve_connection<H: TrainerControlHandler>(
    mut stream: TcpStream,
    handler: Arc<H>,
    timeouts: ControlTimeouts,
) -> io::Result<()> {
    let Some(frame) = read_frame(&mut stream, timeouts.idle_frame).await? else {
        return Ok(());
    };
    let parsed = match parse_frame(&frame, true) {
        Ok(ParseFrame::Complete(command)) => command,
        Ok(ParseFrame::Incomplete) => return Ok(()),
        Err(error) => {
            write_reply(&mut stream, ControlReply::Error(error)).await?;
            return Ok(());
        }
    };
    let reply = handler.handle(parsed);
    write_reply(&mut stream, reply).await?;
    Ok(())
}

async fn read_frame(stream: &mut TcpStream, idle: Duration) -> io::Result<Option<Vec<u8>>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match timeout(idle, stream.read(&mut chunk)).await {
            Err(_) if buffer.is_empty() => return Ok(None),
            Err(_) => break,
            Ok(Ok(0)) => break,
            Ok(Ok(read)) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_CONTROL_FRAME_BYTES {
                    break;
                }
                if buffer.contains(&b'\n') {
                    break;
                }
                if matches!(parse_frame(&buffer, false), Ok(ParseFrame::Complete(_))) {
                    // Non-newline commands: wait for EOF/idle so a split
                    // identity or tick is not truncated.
                }
            }
            Ok(Err(error)) => return Err(error),
        }
    }
    Ok((!buffer.is_empty()).then_some(buffer))
}

async fn write_reply(stream: &mut TcpStream, reply: ControlReply) -> io::Result<()> {
    let bytes = match reply {
        ControlReply::None => return Ok(()),
        ControlReply::Ok => b"OK\n".to_vec(),
        ControlReply::Error(error) => {
            let mut line = error.line().as_bytes().to_vec();
            line.push(b'\n');
            line
        }
        ControlReply::GetAlg(params) => {
            let mut line = params.getalg_line().into_bytes();
            line.push(b'\n');
            line
        }
        ControlReply::Stats(stats) => serde_json::to_vec(&stats).unwrap_or_default(),
        ControlReply::Raw(bytes) => bytes,
    };
    stream.write_all(&bytes).await?;
    stream.flush().await
}

struct AlgCache {
    probed: bool,
    bytes: Option<usize>,
}

/// QLI-side client for one trainer control port.
#[derive(Clone)]
pub struct ControlClient {
    port: u16,
    timeouts: ControlTimeouts,
    failures: Arc<AtomicU32>,
    alg: Arc<Mutex<AlgCache>>,
}

impl ControlClient {
    pub fn new(trainer_type: TrainerType) -> Self {
        Self::with_port(trainer_type.control_port())
    }

    pub fn with_port(port: u16) -> Self {
        Self::with_port_and_timeouts(port, ControlTimeouts::default())
    }

    pub fn with_port_and_timeouts(port: u16, timeouts: ControlTimeouts) -> Self {
        Self {
            port,
            timeouts,
            failures: Arc::new(AtomicU32::new(0)),
            alg: Arc::new(Mutex::new(AlgCache {
                probed: false,
                bytes: None,
            })),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn timeouts(&self) -> ControlTimeouts {
        self.timeouts
    }

    pub fn failures(&self) -> u32 {
        self.failures.load(Ordering::Relaxed)
    }

    /// Fourth consecutive failure gives up until restart (`_updateFailCount > 3`).
    pub fn is_given_up(&self) -> bool {
        WatchdogPolicy::default().control_given_up(self.failures())
    }

    async fn open(&self) -> Result<TcpStream> {
        let connect = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        let stream = timeout(self.timeouts.connect, connect)
            .await
            .map_err(|_| anyhow::anyhow!("control connect timed out"))?
            .with_context(|| format!("control connect to 127.0.0.1:{} failed", self.port))?;
        Ok(stream)
    }

    async fn send(&self, command: WireCommand) -> Result<()> {
        let mut stream = self.open().await?;
        let bytes = command.bytes();
        timeout(self.timeouts.write, stream.write_all(&bytes))
            .await
            .map_err(|_| anyhow::anyhow!("control write timed out"))?
            .context("control write failed")?;
        stream.flush().await.context("control flush failed")?;
        Ok(())
    }

    async fn send_expect_ok(&self, command: WireCommand) -> Result<()> {
        let mut stream = self.open().await?;
        let bytes = command.bytes();
        timeout(self.timeouts.write, stream.write_all(&bytes))
            .await
            .map_err(|_| anyhow::anyhow!("control write timed out"))?
            .context("control write failed")?;
        stream.flush().await.context("control flush failed")?;
        let reply = read_reply(&mut stream, self.timeouts.read, 4096).await?;
        let line = String::from_utf8_lossy(&reply);
        if line.trim().eq_ignore_ascii_case("OK") {
            Ok(())
        } else {
            bail!("control command rejected: {}", line.trim())
        }
    }

    /// `change<identity>`: hot-swap the training id. No reply is read.
    pub async fn change(&self, identity: &str) -> Result<()> {
        if identity.trim().is_empty() {
            bail!("identity must not be empty");
        }
        if self.is_given_up() {
            bail!("control change gave up after {} failures", self.failures());
        }
        match self.send(WireCommand::Change(identity.to_string())).await {
            Ok(()) => {
                self.failures.store(0, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    /// `gflush`: flush the trainer solution queue. No reply is read.
    pub async fn gflush(&self) -> Result<()> {
        self.send(WireCommand::Gflush).await
    }

    /// `utick<tick>`. No reply is read.
    pub async fn utick(&self, tick: u64) -> Result<()> {
        self.send(WireCommand::Utick(tick)).await
    }

    /// `reseed<64 hex>`, uppercased. No reply is read.
    pub async fn reseed(&self, seed_hex: &str) -> Result<()> {
        let seed = parse_seed(seed_hex)?;
        if self.is_given_up() {
            bail!("control reseed gave up after {} failures", self.failures());
        }
        match self.send(WireCommand::Reseed(seed)).await {
            Ok(()) => {
                self.failures.store(0, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    /// Reseed, wait `ReseedToStatsDelayMs`, then confirm `current_seed` through
    /// `rqstat`; the fallback is a process restart.
    pub async fn reseed_and_verify(&self, seed_hex: &str) -> Result<bool> {
        let seed = parse_seed(seed_hex)?;
        let expected = hex::encode_upper(seed);
        self.reseed(&expected).await?;
        tokio::time::sleep(self.timeouts.reseed_delay).await;
        Ok(self.rqstat().await?.seed_matches(&expected))
    }

    /// `rqstat`: parse up to 2048 bytes of `WorkerStats` JSON.
    pub async fn rqstat(&self) -> Result<WorkerStats> {
        let mut stream = self.open().await?;
        timeout(
            self.timeouts.write,
            stream.write_all(&WireCommand::Rqstat.bytes()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("control write timed out"))?
        .context("control write failed")?;
        stream.flush().await.context("control flush failed")?;
        let reply = read_reply(&mut stream, self.timeouts.read, 2048).await?;
        serde_json::from_slice(&reply).context("invalid rqstat JSON")
    }

    /// TCP reachability with the client's 2 s deadline.
    pub async fn is_responsive(&self) -> bool {
        self.open().await.is_ok()
    }

    /// `getalg` probe (`TryProbeAlgParams`), with 1500 ms connect/read.
    pub async fn getalg(&self) -> Result<AnnParams> {
        let mut stream = self.open().await?;
        timeout(
            self.timeouts.probe,
            stream.write_all(&WireCommand::GetAlg.bytes()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("getalg write timed out"))?
        .context("getalg write failed")?;
        stream.flush().await.context("getalg flush failed")?;
        let reply = read_reply(&mut stream, self.timeouts.probe, 512).await?;
        let line = String::from_utf8_lossy(&reply);
        AnnParams::parse_getalg(&line).context("invalid getalg reply")
    }

    /// Probe once and cache the ANN byte length; fall back per epoch.
    pub async fn effective_ann_bytes(&self, epoch: i32) -> usize {
        {
            let cache = self.alg.lock().expect("alg cache poisoned");
            if cache.probed {
                return cache.bytes.unwrap_or_else(|| ann_bytes_for_epoch(epoch));
            }
        }
        let probed = self.getalg().await.ok().map(AnnParams::ann_bytes);
        let mut cache = self.alg.lock().expect("alg cache poisoned");
        cache.probed = true;
        cache.bytes = probed;
        probed.unwrap_or_else(|| ann_bytes_for_epoch(epoch))
    }

    /// Legacy `updpar` (epoch < 233).
    pub async fn update_parent_legacy(&self, parent_id: u64, init_lut: &[u8]) -> Result<()> {
        self.send_expect_ok(WireCommand::UpdPar(updpar_legacy(parent_id, init_lut)))
            .await
    }

    /// Trimode `updpar` (epoch >= 233), validating shift and ANN length.
    pub async fn update_parent_trimode(
        &self,
        parent_id: u64,
        ann: &[u8],
        shift: u64,
        expected_ann_bytes: Option<usize>,
    ) -> Result<()> {
        let payload = updpar_trimode(parent_id, ann, shift, expected_ann_bytes)?;
        self.send_expect_ok(WireCommand::UpdPar(payload)).await
    }

    /// Root legacy parent push: 1728 zero LUT bytes.
    pub async fn push_root_legacy(&self) -> Result<()> {
        self.send_expect_ok(WireCommand::UpdPar(root_legacy_payload()))
            .await
    }

    /// Root trimode parent push: zero ANN of the probed/fallback size.
    pub async fn push_root_trimode(&self, epoch: i32, shift: u64) -> Result<()> {
        let ann_bytes = self.effective_ann_bytes(epoch).await;
        let payload = root_trimode_payload(ann_bytes, shift)?;
        self.send_expect_ok(WireCommand::UpdPar(payload)).await
    }

    /// `updinf` 128-byte mining-info frame.
    pub async fn update_mining_info(&self, frame: [u8; UPDINF_FRAME_BYTES]) -> Result<()> {
        self.send_expect_ok(WireCommand::UpdInf(frame)).await
    }

    /// `extree`, validating the tail ANN against the probed size.
    pub async fn extend_tree(
        &self,
        payload: &ExtreePayload<'_>,
        expected_ann_bytes: Option<usize>,
    ) -> Result<()> {
        let encoded = extree_payload(payload, expected_ann_bytes)?;
        self.send_expect_ok(WireCommand::Extree(encoded)).await
    }

    /// `cantre<pubkey>`: cancel a tree extension.
    pub async fn cancel_extend_tree(&self, pubkey: [u8; 32]) -> Result<()> {
        self.send_expect_ok(WireCommand::Cantre(pubkey)).await
    }

    /// `updcfg`: K/L and optional trimode mode.
    pub async fn update_miner_config(&self, k: u32, l: u32, mode: Option<u32>) -> Result<()> {
        let payload = updcfg_payload(k, l, mode)?;
        self.send_expect_ok(WireCommand::UpdCfg(payload)).await
    }
}

fn parse_seed(seed_hex: &str) -> Result<[u8; 32]> {
    if seed_hex.len() != 64 {
        bail!("expected 64 hex chars, got {}", seed_hex.len());
    }
    let decoded = hex::decode(seed_hex).context("seed is not hex")?;
    decoded
        .try_into()
        .map_err(|_| anyhow::anyhow!("seed must be 32 bytes"))
}

async fn read_reply(stream: &mut TcpStream, deadline: Duration, cap: usize) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        match timeout(deadline, stream.read(&mut chunk)).await {
            Err(_) if buffer.is_empty() => bail!("control reply timed out"),
            Err(_) => break,
            Ok(Ok(0)) => break,
            Ok(Ok(read)) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() >= cap || buffer.contains(&b'\n') {
                    buffer.truncate(cap);
                    break;
                }
            }
            Ok(Err(error)) => return Err(error).context("control read failed"),
        }
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::mpsc;

    /// A fake trainer: records raw frames and answers from a canned script.
    struct FakeTrainer {
        port: u16,
        received: mpsc::UnboundedReceiver<Vec<u8>>,
        shutdown: Arc<AtomicBool>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl FakeTrainer {
        async fn start(replies: Vec<Vec<u8>>) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (sender, received) = mpsc::unbounded_channel();
            let shutdown = Arc::new(AtomicBool::new(false));
            let handle = {
                let shutdown = Arc::clone(&shutdown);
                tokio::spawn(async move {
                    let mut replies = replies.into_iter();
                    while !shutdown.load(Ordering::Relaxed) {
                        let Ok(Ok((mut stream, _))) =
                            timeout(Duration::from_millis(200), listener.accept()).await
                        else {
                            continue;
                        };
                        let mut frame = Vec::new();
                        let _ = timeout(Duration::from_millis(100), stream.read_to_end(&mut frame))
                            .await;
                        let _ = sender.send(frame.clone());
                        if let Some(reply) = replies.next() {
                            let _ = stream.write_all(&reply).await;
                        }
                        let _ = stream.shutdown().await;
                    }
                })
            };
            Self {
                port,
                received,
                shutdown,
                handle,
            }
        }

        async fn next_frame(&mut self) -> Vec<u8> {
            timeout(Duration::from_secs(2), self.received.recv())
                .await
                .unwrap()
                .unwrap()
        }
    }

    impl Drop for FakeTrainer {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::Relaxed);
            self.handle.abort();
        }
    }

    fn client(port: u16) -> ControlClient {
        ControlClient::with_port_and_timeouts(
            port,
            ControlTimeouts {
                connect: Duration::from_secs(1),
                write: Duration::from_secs(1),
                read: Duration::from_secs(1),
                probe: Duration::from_secs(1),
                reseed_delay: Duration::from_millis(1),
                idle_frame: Duration::from_millis(10),
            },
        )
    }

    #[test]
    fn wire_framing_matches_the_client() {
        assert_eq!(WireCommand::Change("ABC".into()).bytes(), b"changeABC");
        assert_eq!(WireCommand::Gflush.bytes(), b"gflush");
        assert_eq!(WireCommand::Utick(42).bytes(), b"utick42");
        assert_eq!(&WireCommand::Reseed([0xab; 32]).bytes()[..8], b"reseedAB");
        assert_eq!(WireCommand::Reseed([0xab; 32]).bytes().len(), 6 + 64);
        assert_eq!(WireCommand::Rqstat.bytes(), b"rqstat");
        assert_eq!(WireCommand::GetAlg.bytes(), b"getalg\n");
        assert_eq!(
            WireCommand::UpdCfg(updcfg_payload(10, 1, None).unwrap()).bytes(),
            b"updcfg0A00000001000000\n"
        );
        assert!(!WireCommand::Rqstat.bytes().contains(&b'\n'));
        assert!(WireCommand::UpdInf([0; 128]).bytes().ends_with(b"\n"));
    }

    #[test]
    fn payload_builders_and_validation() {
        let legacy = updpar_legacy(7, &[1, 2, 3]);
        assert_eq!(legacy[..8], 7u64.to_le_bytes());
        assert_eq!(&legacy[8..], &[1, 2, 3]);

        let ann = vec![9u8; 2176];
        let trimode = updpar_trimode(0, &ann, 5, Some(2176)).unwrap();
        assert_eq!(trimode.len(), 8 + 2176 + 8);
        assert_eq!(&trimode[8 + 2176..], 5u64.to_le_bytes().as_slice());
        assert!(updpar_trimode(0, &[], 0, None).is_err());
        assert!(updpar_trimode(0, &ann, 169, None).is_err());
        assert!(updpar_trimode(0, &ann, 0, Some(1088)).is_err());

        let frame = updinf_frame([1; 32], [2; 32], [3; 32], [4; 32]);
        assert_eq!(frame[0], 1);
        assert_eq!(frame[32], 2);
        assert_eq!(frame[64], 3);
        assert_eq!(frame[96], 4);
        assert_eq!(frame.len(), 128);

        let nonces = [[7u8; 32], [8u8; 32]];
        let payload = ExtreePayload {
            tail_parent_id: 0,
            anchor_tick_digest: [5; 32],
            anchor_tick: 11,
            tail_ann: &ann,
            tail_shift: 3,
            tail_error: 9,
            template_nonces: &nonces,
        };
        let encoded = extree_payload(&payload, Some(2176)).unwrap();
        let decoded = decode_extree(&encoded, 2176).unwrap();
        assert_eq!(decoded.tail_parent_id, 0);
        assert_eq!(decoded.anchor_tick_digest, [5; 32]);
        assert_eq!(decoded.anchor_tick, 11);
        assert_eq!(decoded.tail_ann, ann);
        assert_eq!(decoded.tail_shift, 3);
        assert_eq!(decoded.tail_error, 9);
        assert_eq!(decoded.template_nonces, nonces);
        assert!(decode_extree(&encoded, 1088).is_none());

        let cfg = updcfg_payload(2, 3, Some(2)).unwrap();
        assert_eq!(&cfg[0..4], 2u32.to_le_bytes().as_slice());
        assert_eq!(&cfg[4..8], 3u32.to_le_bytes().as_slice());
        assert_eq!(&cfg[8..12], 2u32.to_le_bytes().as_slice());
        assert!(updcfg_payload(0, 0, Some(4)).is_err());
        assert!(updcfg_payload(0, 0, Some(0)).is_err());
    }

    #[test]
    fn parse_round_trips_every_command() {
        let ann = vec![0u8; 1088];
        let nonces = [[1u8; 32]];
        let extree = extree_payload(
            &ExtreePayload {
                tail_parent_id: 1,
                anchor_tick_digest: [2; 32],
                anchor_tick: 3,
                tail_ann: &ann,
                tail_shift: 4,
                tail_error: 5,
                template_nonces: &nonces,
            },
            Some(1088),
        )
        .unwrap();
        let commands = [
            WireCommand::Change("ID".into()),
            WireCommand::Gflush,
            WireCommand::Utick(99),
            WireCommand::Reseed([0xcd; 32]),
            WireCommand::Rqstat,
            WireCommand::GetAlg,
            WireCommand::UpdPar(updpar_legacy(1, &[1, 2])),
            WireCommand::UpdInf(updinf_frame([1; 32], [2; 32], [3; 32], [4; 32])),
            WireCommand::Extree(extree),
            WireCommand::Cantre([3; 32]),
            WireCommand::UpdCfg(updcfg_payload(1, 2, Some(1)).unwrap()),
        ];
        for command in commands {
            let bytes = command.bytes();
            let parsed = parse_frame(&bytes, true).unwrap();
            assert!(matches!(parsed, ParseFrame::Complete(_)), "{command:?}");
        }
    }

    #[test]
    fn parse_rejects_bad_payloads_with_the_documented_errors() {
        assert_eq!(
            parse_frame(b"updcfg000000000000000004000000\n", true),
            Err(ControlError::Mode)
        );
        assert_eq!(parse_frame(b"updinf00\n", true), Err(ControlError::Param));
        assert_eq!(parse_frame(b"cantre00\n", true), Err(ControlError::Param));
        assert_eq!(parse_frame(b"whatever\n", true), Err(ControlError::Command));
        assert_eq!(parse_frame(b"utick12x\n", true), Err(ControlError::Param));
        assert_eq!(parse_frame(b"", true), Ok(ParseFrame::Incomplete));
        assert_eq!(parse_frame(b"getalg", false), Ok(ParseFrame::Incomplete));
        assert_eq!(
            parse_frame(b"getalg", true),
            Ok(ParseFrame::Complete(ParsedCommand::GetAlg))
        );
    }

    #[test]
    fn partial_command_names_are_incomplete() {
        for prefix in [
            "ch", "gf", "uti", "rese", "rqs", "get", "updp", "updi", "updc", "ext", "can",
        ] {
            assert_eq!(
                parse_frame(prefix.as_bytes(), false),
                Ok(ParseFrame::Incomplete),
                "{prefix}"
            );
        }
    }

    #[tokio::test]
    async fn client_speaks_to_a_fake_trainer() {
        let mut trainer = FakeTrainer::start(vec![
            b"OK\n".to_vec(),
            b"alg pop=64 neigh=16 lut=1\n".to_vec(),
            br#"{"hashrate":[3],"n_solution":1,"total_hashrate":3,"current_id":"id","current_seed":"ABCD","device_names":["gpu"]}"#.to_vec(),
        ])
        .await;
        let client = client(trainer.port);

        client.update_miner_config(10, 1, Some(2)).await.unwrap();
        assert_eq!(
            trainer.next_frame().await,
            b"updcfg0A0000000100000002000000\n"
        );

        let params = client.getalg().await.unwrap();
        assert_eq!(params, AnnParams::new(64, 16, 1).unwrap());
        assert_eq!(params.ann_bytes(), 64 * 16 * 2 + 64 + 64);
        assert_eq!(trainer.next_frame().await, b"getalg\n");

        let stats = client.rqstat().await.unwrap();
        assert_eq!(stats.hashrate, vec![3]);
        assert!(stats.seed_matches("abcd"));
        assert_eq!(trainer.next_frame().await, b"rqstat");
    }

    #[tokio::test]
    async fn no_reply_commands_send_exact_frames() {
        let mut trainer = FakeTrainer::start(vec![]).await;
        let client = client(trainer.port);

        client.change("ABCDEF").await.unwrap();
        assert_eq!(trainer.next_frame().await, b"changeABCDEF");
        client.gflush().await.unwrap();
        assert_eq!(trainer.next_frame().await, b"gflush");
        client.utick(123).await.unwrap();
        assert_eq!(trainer.next_frame().await, b"utick123");
        client.reseed("ab".repeat(32).as_str()).await.unwrap();
        assert_eq!(
            trainer.next_frame().await,
            format!("reseed{}", "AB".repeat(32)).into_bytes()
        );
        assert_eq!(client.failures(), 0);
    }

    #[tokio::test]
    async fn reseed_verification_uses_rqstat() {
        let mut trainer = FakeTrainer::start(vec![
            Vec::new(),
            br#"{"current_seed":"ABAB"}"#.to_vec(),
            br#"{"current_seed":"ABAB"}"#.to_vec(),
        ])
        .await;
        let client = client(trainer.port);
        assert!(client.reseed_and_verify(&"ab".repeat(32)).await.is_ok());
        assert!(client.rqstat().await.unwrap().seed_matches("ABAB"));
        let first = trainer.next_frame().await;
        assert!(first.starts_with(b"reseed"));
    }

    #[tokio::test]
    async fn parent_and_tree_commands_reach_the_fake_trainer() {
        let mut trainer =
            FakeTrainer::start(vec![b"OK\n".to_vec(), b"OK\n".to_vec(), b"OK\n".to_vec()]).await;
        let client = client(trainer.port);

        client.update_parent_legacy(5, &[1, 2]).await.unwrap();
        let legacy = trainer.next_frame().await;
        let mut expected = b"updpar".to_vec();
        expected.extend_from_slice(
            format!("{}\n", hex::encode_upper(updpar_legacy(5, &[1, 2]))).as_bytes(),
        );
        assert_eq!(legacy, expected);

        let ann = vec![0u8; 1088];
        client
            .update_parent_trimode(0, &ann, 3, Some(1088))
            .await
            .unwrap();
        let trimode = trainer.next_frame().await;
        assert!(trimode.starts_with(b"updpar"));
        assert!(trimode.ends_with(b"\n"));
        let decoded =
            hex::decode(String::from_utf8_lossy(&trimode[6..trimode.len() - 1]).as_bytes())
                .unwrap();
        assert_eq!(decoded.len(), 8 + 1088 + 8);
        assert_eq!(&decoded[8 + 1088..], &3u64.to_le_bytes());

        let nonces = [[7u8; 32]];
        let payload = ExtreePayload {
            tail_parent_id: 0,
            anchor_tick_digest: [1; 32],
            anchor_tick: 2,
            tail_ann: &ann,
            tail_shift: 0,
            tail_error: 4,
            template_nonces: &nonces,
        };
        client.extend_tree(&payload, Some(1088)).await.unwrap();
        let extree = trainer.next_frame().await;
        assert!(extree.starts_with(b"extree"));
        let decoded =
            hex::decode(String::from_utf8_lossy(&extree[6..extree.len() - 1]).as_bytes()).unwrap();
        assert_eq!(decoded, extree_payload(&payload, Some(1088)).unwrap());
        assert_eq!(
            decode_extree(&decoded, 1088).unwrap().template_nonces,
            nonces
        );
    }

    #[tokio::test]
    async fn alg_probe_falls_back_to_epoch_defaults() {
        let trainer = FakeTrainer::start(vec![b"not alg\n".to_vec()]).await;
        let fallback = client(trainer.port);
        assert_eq!(fallback.effective_ann_bytes(235).await, 2176);
        assert_eq!(fallback.effective_ann_bytes(236).await, 1088);
        drop(trainer);

        let trainer = FakeTrainer::start(vec![b"alg pop=2 neigh=3 lut=4\n".to_vec()]).await;
        let probed = client(trainer.port);
        assert_eq!(probed.effective_ann_bytes(239).await, 2 * 3 * 2 + 2 + 2 * 4);
        drop(trainer);
    }

    #[tokio::test]
    async fn control_failure_count_gives_up_after_four() {
        // Port 1 is closed: every send fails.
        let client = ControlClient::with_port_and_timeouts(
            1,
            ControlTimeouts {
                connect: Duration::from_millis(50),
                ..ControlTimeouts::default()
            },
        );
        for expected in 1..=4 {
            assert!(client.change("ID").await.is_err());
            assert_eq!(client.failures(), expected);
        }
        assert!(client.is_given_up());
        assert!(client.change("ID").await.is_err());
    }

    struct EchoHandler {
        commands: StdMutex<Vec<ParsedCommand>>,
    }

    impl TrainerControlHandler for EchoHandler {
        fn handle(&self, command: ParsedCommand) -> ControlReply {
            self.commands.lock().unwrap().push(command.clone());
            match command {
                ParsedCommand::Rqstat => ControlReply::Stats(WorkerStats {
                    current_seed: Some("FF".into()),
                    ..WorkerStats::default()
                }),
                ParsedCommand::GetAlg => ControlReply::GetAlg(AnnParams::new(2, 3, 4).unwrap()),
                ParsedCommand::UpdCfg(_)
                | ParsedCommand::UpdPar(_)
                | ParsedCommand::UpdInf(_)
                | ParsedCommand::Extree(_)
                | ParsedCommand::Cantre(_) => ControlReply::Ok,
                _ => ControlReply::None,
            }
        }
    }

    #[tokio::test]
    async fn server_dispatches_and_answers() {
        let server = ControlServer::bind(0).await.unwrap();
        let port = server.local_port().unwrap();
        let handler = Arc::new(EchoHandler {
            commands: StdMutex::new(Vec::new()),
        });
        let task = tokio::spawn(server.serve(Arc::clone(&handler)));

        let client = client(port);
        client.update_miner_config(1, 2, Some(1)).await.unwrap();
        client
            .update_parent_legacy(0, &[0u8; LEGACY_ROOT_LUT_BYTES])
            .await
            .unwrap();
        client
            .update_mining_info(updinf_frame([1; 32], [2; 32], [3; 32], [4; 32]))
            .await
            .unwrap();
        let ann = vec![0u8; 2176];
        client
            .extend_tree(
                &ExtreePayload {
                    tail_parent_id: 0,
                    anchor_tick_digest: [2; 32],
                    anchor_tick: 1,
                    tail_ann: &ann,
                    tail_shift: 0,
                    tail_error: 1,
                    template_nonces: &[],
                },
                Some(2176),
            )
            .await
            .unwrap();
        client.cancel_extend_tree([9; 32]).await.unwrap();
        assert_eq!(
            client.getalg().await.unwrap(),
            AnnParams::new(2, 3, 4).unwrap()
        );
        assert!(client.rqstat().await.unwrap().seed_matches("ff"));
        client.gflush().await.unwrap();
        for _ in 0..100 {
            if handler.commands.lock().unwrap().len() >= 8 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let commands = handler.commands.lock().unwrap();
        assert_eq!(commands.len(), 8);
        assert!(matches!(commands[0], ParsedCommand::UpdCfg(_)));
        assert!(matches!(commands[1], ParsedCommand::UpdPar(_)));
        assert!(matches!(commands[2], ParsedCommand::UpdInf(_)));
        assert!(matches!(commands[3], ParsedCommand::Extree(_)));
        assert!(matches!(commands[4], ParsedCommand::Cantre(_)));
        assert!(matches!(commands[5], ParsedCommand::GetAlg));
        assert!(matches!(commands[6], ParsedCommand::Rqstat));
        assert!(matches!(commands[7], ParsedCommand::Gflush));
        task.abort();
    }

    #[tokio::test]
    async fn server_survives_unknown_and_malformed_commands() {
        let server = ControlServer::bind(0).await.unwrap();
        let port = server.local_port().unwrap();
        let handler = Arc::new(EchoHandler {
            commands: StdMutex::new(Vec::new()),
        });
        let task = tokio::spawn(server.serve(Arc::clone(&handler)));

        for (payload, expected) in [
            (&b"bogus\n"[..], "ERR:cmd"),
            (&b"updcfg000000000000000004000000\n"[..], "ERR:mode"),
            (&b"cantre00\n"[..], "ERR:par"),
        ] {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            stream.write_all(payload).await.unwrap();
            stream.shutdown().await.unwrap();
            let mut reply = Vec::new();
            stream.read_to_end(&mut reply).await.unwrap();
            assert_eq!(String::from_utf8_lossy(&reply).trim(), expected);
        }
        // The server is still alive and answers a valid command.
        assert!(client(port).getalg().await.is_ok());
        task.abort();
    }

    #[test]
    fn watchdog_policy_matches_recovered_timings() {
        let policy = WatchdogPolicy::default();
        assert_eq!(policy.watchdog_interval, Duration::from_secs(2));
        assert_eq!(policy.health_interval, Duration::from_secs(30));
        assert_eq!(policy.health_startup_grace, Duration::from_secs(120));
        assert_eq!(policy.stale_output, Duration::from_secs(90));
        assert_eq!(policy.sigint_grace, Duration::from_secs(15));
        assert_eq!(policy.restart_delay(0), Duration::from_secs(5));
        assert_eq!(policy.restart_delay(1), Duration::from_secs(10));
        assert_eq!(policy.restart_delay(2), Duration::from_secs(20));
        assert_eq!(policy.restart_delay(3), Duration::from_secs(30));
        assert_eq!(policy.restart_delay(99), Duration::from_secs(30));
        assert!(!policy.control_given_up(3));
        assert!(policy.control_given_up(4));
        assert!(!policy.should_restart(Duration::from_secs(10), Duration::from_secs(1000), false));
        assert!(!policy.should_restart(Duration::from_secs(200), Duration::from_secs(10), false));
        assert!(!policy.should_restart(Duration::from_secs(200), Duration::from_secs(1000), true));
        assert!(policy.should_restart(Duration::from_secs(200), Duration::from_secs(1000), false));
    }
}
