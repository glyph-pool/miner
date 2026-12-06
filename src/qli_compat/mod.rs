//! QLI-compatible trainer surface recovered from `qli-Client` 3.14.1.0.
//!
//! The compatibility contract comes from the static decompilation report
//! (`/home/alez/decomp/qli/REPORT.md`, sections 7, 10, 11 and 12) and the
//! decompiled `LocalApiService`, `TcpTrainerConnector`, `AntColonyCoordinator`
//! and `LocalApiJsonContext` sources. Nothing here talks to a production
//! endpoint: the module is transport-agnostic policy, framing and state.
//!
//! Two independent surfaces are covered:
//!
//! * [`control`] — the loopback ASCII command protocol a QLI client speaks to
//!   a trainer on `127.0.0.1:31111` (CPU) / `:31112` (GPU), plus the matching
//!   client and the watchdog/restart timing rules.
//! * [`crate::local_api`] — the local HTTP API a QLI client exposes so a
//!   third-party runner can pull mining context and submit tree chains.
//!
//! [`report`], [`stdout`] and [`nonce`] hold the shared data shapes: the pool
//! report fields (`WorkerStats`, `ReportRequest`), the trainer stdout contract
//! and the nonce stamping offsets that keep a QLI client from relaunching the
//! worker.
//!
//! Unresolved fields recovered from the report are marked `UNRESOLVED` where
//! they appear. `extree` combination semantics (`tailParentId = 0`), whether
//! trimode `updpar` shift is cumulative, and the worker-side meaning of `K`,
//! `L` and `mode` are worker internals and are not claimed here.

pub mod control;
pub mod nonce;
pub mod report;
pub mod stdout;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Trainer control port for a CPU worker (`TcpTrainerPorts.CPU`).
pub const CPU_CONTROL_PORT: u16 = 31111;
/// Trainer control port for a GPU worker (`TcpTrainerPorts.GPU`).
pub const GPU_CONTROL_PORT: u16 = 31112;

/// `updinf` frame length: four 32-byte fields.
pub const UPDINF_FRAME_BYTES: usize = 128;
/// Highest trimode shift the client will send; the miner answers `ERR:par`
/// above it.
pub const TRIMODE_SHIFT_CAP: u64 = 168;
/// Root legacy parent LUT length pushed by the client (`1728` zero bytes).
pub const LEGACY_ROOT_LUT_BYTES: usize = 1728;

/// Minimum epoch ANN size fallback, used when `getalg` does not answer.
///
/// Mirrors `AntColonyConst.AntColonyAnnBytesFor`: `2176` below epoch 236,
/// `1088` for 236..238, `34816` from epoch 239.
pub fn ann_bytes_for_epoch(epoch: i32) -> usize {
    if epoch < 236 {
        2176
    } else if epoch < 239 {
        1088
    } else {
        34816
    }
}

/// `pop` / `neigh` / `lut` as reported by the `getalg` command.
///
/// The derived ANN length is `pop * neigh * 2 + pop + pop * lut`, the formula
/// `TcpTrainerConnector.TryProbeAlgParams` uses after probing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnParams {
    pub pop: u32,
    pub neigh: u32,
    pub lut: u32,
}

impl AnnParams {
    pub fn new(pop: u32, neigh: u32, lut: u32) -> Option<Self> {
        if pop == 0 || neigh == 0 || lut == 0 {
            return None;
        }
        Some(Self { pop, neigh, lut })
    }

    /// ANN byte length derived from the probed algorithm parameters.
    pub fn ann_bytes(self) -> usize {
        self.pop as usize * self.neigh as usize * 2
            + self.pop as usize
            + self.pop as usize * self.lut as usize
    }

    /// Render the exact `getalg` reply line: `alg pop=<n> neigh=<n> lut=<n>`.
    pub fn getalg_line(self) -> String {
        format!("alg pop={} neigh={} lut={}", self.pop, self.neigh, self.lut)
    }

    /// Parse the `getalg` reply line. Requires the `alg ` prefix and all three
    /// values greater than zero, exactly like the client probe.
    pub fn parse_getalg(line: &str) -> Option<Self> {
        let line = line.trim();
        let (prefix, rest) = line.split_at_checked(4)?;
        if !prefix.eq_ignore_ascii_case("alg ") {
            return None;
        }
        let mut pop = 0;
        let mut neigh = 0;
        let mut lut = 0;
        for token in rest.split(' ') {
            if let Some(value) = token.strip_prefix("pop=") {
                pop = value.parse().ok()?;
            } else if let Some(value) = token.strip_prefix("neigh=") {
                neigh = value.parse().ok()?;
            } else if let Some(value) = token.strip_prefix("lut=") {
                lut = value.parse().ok()?;
            }
        }
        Self::new(pop, neigh, lut)
    }
}

/// Trainer kinds with the numeric values the pool uses.
///
/// Recovered from `li.qubic.lib.model.Interfaces.Training.TrainerType`. The
/// pool wire format is a number (`"TrainerType":2`), so serialization is
/// numeric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum TrainerType {
    Generic = 0,
    Avx2 = 1,
    Avx512 = 2,
    Cuda = 3,
    Amd = 4,
    FarmConnect = 5,
    Skylake = 6,
    CudaHybridAvx2 = 7,
    CudaHybridAvx512 = 8,
    CudaHybridSkylake = 9,
    Arm64 = 10,
    Xmr = 80,
    Stratum = 90,
    Unknown = 99,
    Gateway = 100,
    CudaRemote = 101,
}

impl TrainerType {
    pub fn number(self) -> u32 {
        self as u32
    }

    pub fn from_number(value: u32) -> Self {
        match value {
            0 => Self::Generic,
            1 => Self::Avx2,
            2 => Self::Avx512,
            3 => Self::Cuda,
            4 => Self::Amd,
            5 => Self::FarmConnect,
            6 => Self::Skylake,
            7 => Self::CudaHybridAvx2,
            8 => Self::CudaHybridAvx512,
            9 => Self::CudaHybridSkylake,
            10 => Self::Arm64,
            80 => Self::Xmr,
            90 => Self::Stratum,
            100 => Self::Gateway,
            101 => Self::CudaRemote,
            _ => Self::Unknown,
        }
    }

    /// Parse a trainer name from pool JSON dictionary keys.
    pub fn from_name(value: &str) -> Option<Self> {
        Some(match value.to_ascii_uppercase().as_str() {
            "GENERIC" => Self::Generic,
            "AVX2" => Self::Avx2,
            "AVX512" => Self::Avx512,
            "CUDA" => Self::Cuda,
            "AMD" => Self::Amd,
            "FARMCONNECT" => Self::FarmConnect,
            "SKYLAKE" => Self::Skylake,
            "CUDAHYBRIDAVX2" => Self::CudaHybridAvx2,
            "CUDAHYBRIDAVX512" => Self::CudaHybridAvx512,
            "CUDAHYBRIDSKYLAKE" => Self::CudaHybridSkylake,
            "ARM64" => Self::Arm64,
            "XMR" => Self::Xmr,
            "STRATUM" => Self::Stratum,
            "GATEWAY" => Self::Gateway,
            "CUDAREMOTE" => Self::CudaRemote,
            "UNKNOWN" => Self::Unknown,
            _ => return None,
        })
    }

    /// Enum name used as a dictionary key in pool JSON (`"AVX512"`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Generic => "GENERIC",
            Self::Avx2 => "AVX2",
            Self::Avx512 => "AVX512",
            Self::Cuda => "CUDA",
            Self::Amd => "AMD",
            Self::FarmConnect => "FARMCONNECT",
            Self::Skylake => "SKYLAKE",
            Self::CudaHybridAvx2 => "CUDAHYBRIDAVX2",
            Self::CudaHybridAvx512 => "CUDAHYBRIDAVX512",
            Self::CudaHybridSkylake => "CUDAHYBRIDSKYLAKE",
            Self::Arm64 => "ARM64",
            Self::Xmr => "XMR",
            Self::Stratum => "Stratum",
            Self::Unknown => "UNKNOWN",
            Self::Gateway => "GATEWAY",
            Self::CudaRemote => "CUDAREMOTE",
        }
    }

    /// True when the kind drives one or more GPUs.
    pub fn is_gpu(self) -> bool {
        matches!(
            self,
            Self::Cuda
                | Self::CudaHybridAvx2
                | Self::CudaHybridAvx512
                | Self::CudaHybridSkylake
                | Self::CudaRemote
                | Self::Amd
        )
    }

    /// Control port a client opens for this trainer kind. The client picks the
    /// CPU port for CPU kinds and the GPU port for everything else.
    pub fn control_port(self) -> u16 {
        if self.is_gpu() {
            GPU_CONTROL_PORT
        } else {
            CPU_CONTROL_PORT
        }
    }
}

impl Serialize for TrainerType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.number())
    }
}

impl<'de> Deserialize<'de> for TrainerType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NumberVisitor;
        impl Visitor<'_> for NumberVisitor {
            type Value = TrainerType;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a TrainerType number")
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(TrainerType::from_number(value as u32))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(TrainerType::from_number(value.max(0) as u32))
            }
        }
        deserializer.deserialize_u32(NumberVisitor)
    }
}

/// Trainer flag strings carried by `TrainerResponse.Flags` and the `*.lock`
/// cache. Only flags that influence this compatibility surface are modelled;
/// the list is the full one recovered from the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrainerFlag {
    Windows,
    Linux,
    Osx,
    Wine,
    Comm,
    Service,
    Avx512,
    Arm,
    IsGpu,
    AmdGpu,
    IdleRunner,
    Pps,
    SelfManaged,
    LocalApi,
    Cuda,
    Cpu,
    CpuCache,
    Ram,
}

impl TrainerFlag {
    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "WINDOWS",
            Self::Linux => "LINUX",
            Self::Osx => "OSX",
            Self::Wine => "WINE",
            Self::Comm => "COMM",
            Self::Service => "SERVICE",
            Self::Avx512 => "AVX512",
            Self::Arm => "ARM",
            Self::IsGpu => "ISGPU",
            Self::AmdGpu => "AMDGPU",
            Self::IdleRunner => "ISIDLERUNNER",
            Self::Pps => "PPS",
            Self::SelfManaged => "SELFMANAGED",
            Self::LocalApi => "LOCALAPI",
            Self::Cuda => "CUDA",
            Self::Cpu => "CPU",
            Self::CpuCache => "CPUCACHE",
            Self::Ram => "RAM",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_uppercase().as_str() {
            "WINDOWS" => Self::Windows,
            "LINUX" => Self::Linux,
            "OSX" => Self::Osx,
            "WINE" => Self::Wine,
            "COMM" => Self::Comm,
            "SERVICE" => Self::Service,
            "AVX512" => Self::Avx512,
            "ARM" => Self::Arm,
            "ISGPU" => Self::IsGpu,
            "AMDGPU" => Self::AmdGpu,
            "ISIDLERUNNER" => Self::IdleRunner,
            "PPS" => Self::Pps,
            "SELFMANAGED" => Self::SelfManaged,
            "LOCALAPI" => Self::LocalApi,
            "CUDA" => Self::Cuda,
            "CPU" => Self::Cpu,
            "CPUCACHE" => Self::CpuCache,
            "RAM" => Self::Ram,
            _ => return None,
        })
    }
}

/// Capability strings sent in `AuthenticateRequest.Caps`.
///
/// Recovered order: `tree-extend` when the trainer type is tree capable and
/// `EnableTreeTemplates` is set, `gateway` when the CPU call scheme contains
/// `gateway`, then `tunnel-deflate` unconditionally.
///
/// `tree_capable` is a parameter because the recovered client calls
/// `trainerType.IsBpp9000TreeCapable()`, whose per-type membership is not in
/// the report (`UNRESOLVED`).
pub fn caps(tree_extend: bool, gateway_call_scheme: bool) -> Vec<&'static str> {
    let mut caps = Vec::with_capacity(3);
    if tree_extend {
        caps.push("tree-extend");
    }
    if gateway_call_scheme {
        caps.push("gateway");
    }
    caps.push("tunnel-deflate");
    caps
}

/// Cadence and timeout constants recovered from the client IL.
pub mod cadence {
    use std::time::Duration;

    /// Fast task poll before the first assignment and after one is cleared.
    pub const TASK_POLL_FAST: Duration = Duration::from_secs(10);
    /// Steady task poll once an assignment exists (`TaskRequestInterval`).
    pub const TASK_POLL_STEADY: Duration = Duration::from_secs(300);
    /// Pool report interval (`SendReportInterval`).
    pub const REPORT: Duration = Duration::from_secs(60);
    /// Trainer hash/update request interval (`WorkerUpdateRequestInterval`).
    pub const WORKER_UPDATE: Duration = Duration::from_secs(600);
    /// Per-type download request throttle (`MaxDownloadRequestInterval`).
    pub const DOWNLOAD_THROTTLE: Duration = Duration::from_secs(60);
    /// Solution directory scan interval.
    pub const SOLUTION_SCAN: Duration = Duration::from_secs(5);
    /// Client version check interval.
    pub const AUTO_UPDATE: Duration = Duration::from_secs(1800);
    /// Delay between `reseed` and the `rqstat` verification.
    pub const RESEED_VERIFY: Duration = Duration::from_millis(500);
    /// Seed flush repeat until `EndTick` or the cap.
    pub const SEED_FLUSH_REPEAT: Duration = Duration::from_secs(5);
    /// Maximum seed flush window.
    pub const SEED_FLUSH_CAP: Duration = Duration::from_secs(120);
    /// Health check interval.
    pub const HEALTH_CHECK: Duration = Duration::from_secs(30);
    /// Health failure grace before a restart.
    pub const HEALTH_GRACE: Duration = Duration::from_secs(120);
    /// Stale stdout threshold.
    pub const STALE_OUTPUT: Duration = Duration::from_secs(90);
    /// TCP control port probe timeout.
    pub const TCP_PROBE: Duration = Duration::from_secs(2);
    /// `getalg` probe timeout (connect and read).
    pub const ALG_PROBE: Duration = Duration::from_millis(1500);
    /// `fresh anchor` and other pool lookups through the local API.
    pub const LOCAL_STATUS: Duration = Duration::from_secs(10);
    /// Local tree submission timeout.
    pub const LOCAL_SUBMIT: Duration = Duration::from_secs(30);
    /// Pool WebSocket connect timeout.
    pub const WS_CONNECT: Duration = Duration::from_secs(15);
    /// Reconnect delay after a failed pool connection.
    pub const WS_RECONNECT: Duration = Duration::from_secs(5);
    /// Authentication retries and spacing.
    pub const AUTH_RETRIES: u32 = 3;
    pub const AUTH_RETRY_DELAY: Duration = Duration::from_secs(2);
    /// Anchor staleness window in network ticks.
    pub const ANCHOR_STALE_TICKS: u64 = 15_000;
    /// Assigned tree template TTL and orphan sweep cadence.
    pub const TEMPLATE_TTL: Duration = Duration::from_secs(3600);
    pub const TEMPLATE_SWEEP: Duration = Duration::from_secs(900);
    /// Local API cache durations.
    pub const FRESH_ANCHOR_CACHE: Duration = Duration::from_secs(30);
    pub const ADDRESS_CACHE: Duration = Duration::from_secs(2);
    pub const TREE_STATUS_CACHE: Duration = Duration::from_secs(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ann_sizes_match_epoch_fallbacks() {
        assert_eq!(ann_bytes_for_epoch(235), 2176);
        assert_eq!(ann_bytes_for_epoch(236), 1088);
        assert_eq!(ann_bytes_for_epoch(238), 1088);
        assert_eq!(ann_bytes_for_epoch(239), 34816);
    }

    #[test]
    fn getalg_round_trips_and_derives_ann_bytes() {
        let params = AnnParams::new(64, 16, 1).unwrap();
        assert_eq!(params.ann_bytes(), 64 * 16 * 2 + 64 + 64);
        let line = params.getalg_line();
        assert_eq!(line, "alg pop=64 neigh=16 lut=1");
        assert_eq!(AnnParams::parse_getalg(&line), Some(params));
        assert_eq!(AnnParams::parse_getalg("alg pop=0 neigh=1 lut=1"), None);
        assert_eq!(AnnParams::parse_getalg("nonsense"), None);
        assert_eq!(
            AnnParams::parse_getalg("ALG pop=64 neigh=16 lut=1"),
            Some(params)
        );
    }

    #[test]
    fn trainer_type_numbers_and_ports() {
        assert_eq!(TrainerType::Avx512.number(), 2);
        assert_eq!(TrainerType::from_number(2), TrainerType::Avx512);
        assert_eq!(TrainerType::from_number(1234), TrainerType::Unknown);
        assert_eq!(TrainerType::Cuda.control_port(), GPU_CONTROL_PORT);
        assert_eq!(TrainerType::Avx2.control_port(), CPU_CONTROL_PORT);
        for kind in [
            TrainerType::Avx2,
            TrainerType::CudaHybridAvx512,
            TrainerType::Arm64,
        ] {
            assert_eq!(TrainerType::from_name(kind.name()), Some(kind));
        }
        assert_eq!(
            TrainerType::from_name("stratum"),
            Some(TrainerType::Stratum)
        );
        assert_eq!(TrainerType::from_name("nope"), None);
    }

    #[test]
    fn caps_order_matches_the_client() {
        assert_eq!(caps(false, false), vec!["tunnel-deflate"]);
        assert_eq!(caps(true, false), vec!["tree-extend", "tunnel-deflate"]);
        assert_eq!(
            caps(true, true),
            vec!["tree-extend", "gateway", "tunnel-deflate"]
        );
    }

    #[test]
    fn trainer_flags_round_trip() {
        for flag in [
            TrainerFlag::Linux,
            TrainerFlag::LocalApi,
            TrainerFlag::SelfManaged,
            TrainerFlag::Pps,
        ] {
            assert_eq!(TrainerFlag::parse(flag.name()), Some(flag));
        }
        assert_eq!(TrainerFlag::parse("nope"), None);
    }
}
