//! `gpu-bench` and `gpu-search`: CUDA parity and throughput tools.
//!
//! Every result is compared with the scalar oracle (and with the reference
//! vectors when they carry expectations). Any score, shift or ANN mismatch is a
//! hard failure: the backend is never reported as usable when it is not exact.

use std::path::PathBuf;
use std::str::FromStr;

use crate::scoring::EngineConfig;

/// Runtime device selection for the miner (`--device`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceMode {
    Auto,
    Cpu,
    Gpu,
    Both,
}

/// Effective mode a resolved plan reports at registration. `auto` has already
/// been resolved by the time a worker registers: no GPU means CPU, and a GPU
/// with CPU scanning means `both`.
pub fn effective_device_mode(has_gpu: bool, cpu_scan: bool) -> &'static str {
    match (has_gpu, cpu_scan) {
        (false, _) => "cpu",
        (true, true) => "both",
        (true, false) => "gpu",
    }
}

impl DeviceMode {
    pub fn name(self) -> &'static str {
        match self {
            DeviceMode::Auto => "auto",
            DeviceMode::Cpu => "cpu",
            DeviceMode::Gpu => "gpu",
            DeviceMode::Both => "both",
        }
    }
}

impl FromStr for DeviceMode {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "auto" => Ok(DeviceMode::Auto),
            "cpu" => Ok(DeviceMode::Cpu),
            "gpu" => Ok(DeviceMode::Gpu),
            "both" => Ok(DeviceMode::Both),
            other => Err(format!("unknown device mode '{other}' (auto|cpu|gpu|both)")),
        }
    }
}

/// A GPU selected for this process.
#[derive(Clone, Debug)]
pub struct GpuDescriptor {
    pub index: usize,
    pub name: String,
}

/// Result of resolving `--device`/`--gpu` for the miner.
#[derive(Clone, Debug, Default)]
pub struct ResolvedDevices {
    pub gpus: Vec<GpuDescriptor>,
    /// Why no GPU is in the plan (only when GPU use was possible/expected).
    pub fallback_reason: Option<String>,
}

pub struct SearchOptions {
    pub task: PathBuf,
    pub seed: [u8; 32],
    pub pubkey: [u8; 32],
    pub nonces: Vec<[u8; 32]>,
    /// Lease exports (`scan_input.json`) to scan end to end instead of the
    /// explicit nonce list. Overrides seed/pubkey/nonces/thresholds.
    pub leases: Vec<PathBuf>,
    /// Number of leading nonces that are compared with the scalar oracle in
    /// addition to every admissible candidate.
    pub verify_samples: usize,
    /// Directory where the best network (and admissible ones) is written.
    pub ann_out: Option<PathBuf>,
    /// Parent network and shift for an ant (parent-child) walk.
    pub parent: Option<(Vec<u8>, u32)>,
    pub anchor: Option<[u8; 32]>,
    pub limit: u32,
    pub engine_config: EngineConfig,
    /// CUDA devices to use (first is used for the single-nonce path).
    pub gpus: Vec<usize>,
    /// Compare each result with the scalar oracle (default on).
    pub verify: bool,
}

pub struct BenchOptions {
    pub task: PathBuf,
    pub vectors: PathBuf,
    pub engine_config: EngineConfig,
    pub rows: usize,
    pub all: bool,
    pub chain: Option<u32>,
    /// How many rows/chains also get a full scalar-oracle comparison.
    pub oracle: usize,
    pub gpus: Vec<usize>,
    /// Synthetic canonical walks measured for throughput.
    pub walks: usize,
    pub rounds: usize,
    /// Seed for the synthetic benchmark walks (defaults to the first row).
    pub bench_seed: Option<[u8; 32]>,
    pub bench_pubkey: Option<[u8; 32]>,
    /// Walks per kernel launch when replaying vectors.
    pub batch: usize,
}

#[cfg(not(feature = "cuda"))]
mod imp {
    use super::{BenchOptions, DeviceMode, ResolvedDevices, SearchOptions};
    use anyhow::{Result, bail};

    const NO_CUDA: &str = "this binary was built without the `cuda` feature; build with --features cuda for GPU support";

    pub fn search(_options: &SearchOptions) -> Result<bool> {
        bail!(NO_CUDA)
    }

    pub fn bench(_options: &BenchOptions) -> Result<bool> {
        bail!(NO_CUDA)
    }

    pub fn parse_gpus(_spec: &str) -> Result<Vec<usize>> {
        bail!(NO_CUDA)
    }

    pub fn resolve_devices(mode: DeviceMode) -> Result<ResolvedDevices> {
        match mode {
            DeviceMode::Cpu => Ok(ResolvedDevices::default()),
            DeviceMode::Auto => Ok(ResolvedDevices {
                gpus: Vec::new(),
                fallback_reason: Some(NO_CUDA.to_string()),
            }),
            DeviceMode::Gpu | DeviceMode::Both => bail!("{NO_CUDA}"),
        }
    }
}

#[cfg(feature = "cuda")]
mod devices {
    use super::{DeviceMode, GpuDescriptor, ResolvedDevices};
    use crate::gpu;
    use anyhow::{Result, anyhow, bail};

    pub fn resolve(mode: DeviceMode, requested: &[usize]) -> Result<ResolvedDevices> {
        if mode == DeviceMode::Cpu {
            if !requested.is_empty() {
                bail!("--gpu was given together with --device cpu");
            }
            return Ok(ResolvedDevices::default());
        }
        let devices = match gpu::probe() {
            Ok(devices) => devices,
            Err(reason) => {
                return match mode {
                    DeviceMode::Auto => Ok(ResolvedDevices {
                        gpus: Vec::new(),
                        fallback_reason: Some(reason),
                    }),
                    _ => Err(anyhow!("CUDA is not usable on this host: {reason}")),
                };
            }
        };
        if devices.is_empty() {
            return match mode {
                DeviceMode::Auto => Ok(ResolvedDevices {
                    gpus: Vec::new(),
                    fallback_reason: Some("no CUDA device is present".to_string()),
                }),
                _ => Err(anyhow!("no CUDA device is present")),
            };
        }
        let selected: Vec<GpuDescriptor> = if requested.is_empty() {
            devices
                .iter()
                .map(|device| GpuDescriptor {
                    index: device.index,
                    name: format!("{} (sm_{}{})", device.name, device.major, device.minor),
                })
                .collect()
        } else {
            let mut selected = Vec::new();
            for index in requested {
                let info = devices
                    .iter()
                    .find(|device| device.index == *index)
                    .ok_or_else(|| {
                        anyhow!(
                            "CUDA device {index} does not exist (available: {})",
                            devices
                                .iter()
                                .map(|device| device.index.to_string())
                                .collect::<Vec<_>>()
                                .join(",")
                        )
                    })?;
                selected.push(GpuDescriptor {
                    index: info.index,
                    name: format!("{} (sm_{}{})", info.name, info.major, info.minor),
                });
            }
            selected
        };
        Ok(ResolvedDevices {
            gpus: selected,
            fallback_reason: None,
        })
    }
}

#[cfg(feature = "cuda")]
mod imp {
    use super::{BenchOptions, SearchOptions};
    use crate::gpu::{self, DeviceInfo, Gpu, Job, Out};
    use crate::scoring::{
        ANN_BYTES, Engine, EngineConfig, EngineKind, POPULATION, Scored, ann_digest,
        is_canonical_nonce, parse_hex32,
    };
    use crate::vectors::{self, AntChain, Dataset, StandaloneRow};
    use anyhow::{Context, Result, anyhow, bail};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Instant;

    type StandaloneGroup<'a> = ([u8; 32], Vec<(usize, &'a StandaloneRow)>);
    type AntGroup<'a> = ([u8; 32], Vec<(usize, &'a AntChain)>);
    type SyntheticJobs = (Engine, [u8; 32], Vec<Job>, Vec<[u8; 32]>);

    pub fn parse_gpus(spec: &str) -> Result<Vec<usize>> {
        let devices = gpu::probe().map_err(|error| anyhow!(error))?;
        let spec = spec.trim();
        if spec.eq_ignore_ascii_case("all") {
            return Ok(devices.iter().map(|device| device.index).collect());
        }
        let mut selected = Vec::new();
        for part in spec.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let index: usize = part
                .parse()
                .with_context(|| format!("invalid GPU index '{part}'"))?;
            if !devices.iter().any(|device| device.index == index) {
                bail!(
                    "GPU {index} is not present (available: {})",
                    devices
                        .iter()
                        .map(|device| device.index.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                );
            }
            selected.push(index);
        }
        if selected.is_empty() {
            bail!("no GPU selected");
        }
        Ok(selected)
    }

    pub fn job_for_root(
        engine: &mut Engine,
        config: &EngineConfig,
        pubkey: &[u8; 32],
        nonce: &[u8; 32],
    ) -> Result<Job> {
        let ann = engine.root_ann(pubkey);
        let seeds = engine.mutation_seeds(pubkey, nonce, None);
        let l = u32::from(nonce[1] & 0x0F);
        let mode = u32::from((nonce[1] >> 4) & 0x03);
        Job::new(
            &ann,
            seeds,
            config.shift_limit,
            0,
            l,
            u32::from(nonce[2]),
            mode,
        )
    }

    pub fn job_for_parent(
        engine: &mut Engine,
        parent_ann: &[u8],
        parent_shift: u32,
        limit: u32,
        pubkey: &[u8; 32],
        nonce: &[u8; 32],
        anchor: &[u8; 32],
    ) -> Result<Job> {
        let seeds = engine.mutation_seeds(pubkey, nonce, Some(anchor));
        let l = u32::from(nonce[1] & 0x0F);
        let mode = u32::from((nonce[1] >> 4) & 0x03);
        Job::new(
            parent_ann,
            seeds,
            limit,
            parent_shift,
            l,
            u32::from(nonce[2]),
            mode,
        )
    }

    fn out_digest(out: &Out) -> String {
        hex::encode(ann_digest(&out.ann))
    }

    fn scored_digest(scored: &Scored) -> String {
        hex::encode(ann_digest(&scored.ann))
    }

    fn compare_out(out: &Out, scored: &Scored) -> Result<()> {
        if out.error != scored.error
            || out.shift != scored.shift
            || out.valid != scored.valid
            || out.ann != scored.ann
        {
            bail!(
                "GPU/oracle mismatch: gpu(error={}, shift={}, valid={}, ann={}) oracle(error={}, \
                 shift={}, valid={}, ann={})",
                out.error,
                out.shift,
                out.valid,
                out_digest(out),
                scored.error,
                scored.shift,
                scored.valid,
                scored_digest(scored)
            );
        }
        Ok(())
    }

    fn child_hash(ann: &[u8]) -> u32 {
        let digest = ann_digest(ann);
        u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
    }

    /// The C++ engine refuses a malformed parent before walking. Mirror that so
    /// the GPU never runs a job the oracle would have rejected.
    fn validate_parent(parent: &[u8]) -> Result<()> {
        if parent.len() != ANN_BYTES {
            bail!(
                "parent network must be {ANN_BYTES} bytes, got {}",
                parent.len()
            );
        }
        for (index, chunk) in parent[..POPULATION * 3 * 2].chunks_exact(2).enumerate() {
            let wiring = u16::from_le_bytes([chunk[0], chunk[1]]);
            if u32::from(wiring) >= POPULATION as u32 {
                bail!("parent network wiring[{index}] = {wiring} is not a valid neuron index");
            }
        }
        Ok(())
    }

    struct LeaseInput {
        lease_id: String,
        seed: [u8; 32],
        pubkey: [u8; 32],
        base_nonce: [u8; 32],
        targets: Vec<u8>,
        anchor: Option<[u8; 32]>,
        /// Ant parent carried by the lease; absent means the derived root.
        parent_ann: Option<Vec<u8>>,
        parent_shift: u32,
        parent_score: Option<u32>,
        config: EngineConfig,
        count: u64,
    }

    fn parse_lease(path: &std::path::Path) -> Result<LeaseInput> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let value: serde_json::Value =
            serde_json::from_str(&text).context("lease export is not valid JSON")?;
        let task = value.get("task").context("lease export has no task")?;
        let field = |name: &str| -> Result<String> {
            task.get(name)
                .and_then(|value| value.as_str())
                .map(str::to_string)
                .with_context(|| format!("lease task has no '{name}'"))
        };
        let config = EngineConfig {
            advance_threshold: task
                .get("advance_threshold")
                .and_then(|value| value.as_u64())
                .context("lease task has no advance_threshold")?
                as u32,
            population: task
                .get("population_threshold")
                .and_then(|value| value.as_u64())
                .context("lease task has no population_threshold")? as u32,
            solution_threshold: task
                .get("solution_threshold")
                .and_then(|value| value.as_u64())
                .context("lease task has no solution_threshold")?
                as u32,
            shift_limit: task
                .get("shift_limit")
                .and_then(|value| value.as_u64())
                .context("lease task has no shift_limit")? as u32,
        };
        let raw_targets = field("targets")?;
        let raw_targets = raw_targets.trim();
        let targets = if raw_targets.len() >= crate::scoring::WINDOW_WIDTH
            && raw_targets.bytes().all(|byte| byte == b'0' || byte == b'1')
            && raw_targets.len() <= 2 * crate::scoring::WINDOW_WIDTH
        {
            raw_targets.bytes().map(|byte| byte - b'0').collect()
        } else {
            hex::decode(raw_targets).context("lease targets are neither bits nor hex")?
        };
        let anchor = task
            .get("anchor")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .map(parse_hex32)
            .transpose()?;
        let parent_ann = task
            .get("parent_ann")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .map(|value| hex::decode(value.trim()).context("lease parent_ann is not hex"))
            .transpose()?;
        if let Some(parent) = &parent_ann {
            validate_parent(parent)?;
        }
        Ok(LeaseInput {
            lease_id: value
                .get("lease_id")
                .and_then(|value| value.as_str())
                .unwrap_or("")
                .to_string(),
            seed: parse_hex32(&field("mining_seed")?)?,
            pubkey: parse_hex32(&field("public_key")?)?,
            base_nonce: parse_hex32(&field("nonce")?)?,
            targets,
            anchor,
            parent_ann,
            parent_shift: task
                .get("parent_shift")
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as u32,
            parent_score: task
                .get("parent_score")
                .and_then(|value| value.as_u64())
                .map(|value| value as u32),
            config,
            count: value
                .get("nonce_count")
                .and_then(|value| value.as_u64())
                .unwrap_or(512),
        })
    }

    fn scan_lease(options: &SearchOptions, path: &std::path::Path, device: usize) -> Result<bool> {
        use crate::scoring::{Engine, EngineKind, strictly_better};
        let input = parse_lease(path)?;
        if input.parent_ann.is_some() && input.anchor.is_none() {
            bail!("a parented lease scan needs the anchor tick digest");
        }
        let ant = input.anchor.is_some() || input.parent_ann.is_some();
        let devices = gpu::probe().map_err(|error| anyhow!(error))?;
        if !devices.iter().any(|info| info.index == device) {
            bail!("CUDA device {device} does not exist");
        }
        let mut engine =
            Engine::from_targets(input.seed, &input.targets, EngineKind::Scalar, input.config)?;
        let targets = engine.targets();
        let (control, output) = engine.control_output();
        let root = engine.root_ann(&input.pubkey);
        // A lease walks from the parent node it carries; only a root lease
        // starts from the derived root. Walking an ant lease from the root was
        // the diagnostic tool's old bug.
        let (parent_ann, parent_shift): (&[u8], u32) = match &input.parent_ann {
            Some(ann) => (ann.as_slice(), input.parent_shift),
            None => (root.as_slice(), 0),
        };
        let mut gates: Vec<(u32, u32)> = Vec::new();
        if let Some(score) = input.parent_score {
            gates.push((parent_shift, score));
        }
        if input.parent_ann.is_some() {
            let (error, shift) =
                engine.parent_rating(parent_ann, parent_shift, input.config.shift_limit)?;
            gates.push((shift, error));
        }
        let admissible_now = |shift: u32, error: u32| -> bool {
            if gates.is_empty() {
                shift > 0 || error <= input.config.solution_threshold
            } else {
                gates.iter().all(|&(parent_shift, parent_error)| {
                    strictly_better(shift, error, parent_shift, parent_error)
                })
            }
        };

        let mut jobs = Vec::new();
        let mut nonces = Vec::new();
        for offset in 0..input.count {
            let mut nonce = input.base_nonce;
            nonce[24..].copy_from_slice(&offset.to_be_bytes());
            if !is_canonical_nonce(&nonce, ant) {
                continue;
            }
            let seeds = engine.mutation_seeds(&input.pubkey, &nonce, input.anchor.as_ref());
            let l = u32::from(nonce[1] & 0x0F);
            let mode = u32::from((nonce[1] >> 4) & 0x03);
            jobs.push(Job::new(
                parent_ann,
                seeds,
                input.config.shift_limit,
                parent_shift,
                l,
                u32::from(nonce[2]),
                mode,
            )?);
            nonces.push((offset, nonce));
        }
        if jobs.is_empty() {
            bail!("no canonical nonce in the authorised range");
        }
        println!(
            "{}",
            json!({
                "event": "scan_start",
                "lease_id": input.lease_id,
                "gpu": device,
                "nonces": jobs.len(),
                "shift_limit": input.config.shift_limit,
                "advance_threshold": input.config.advance_threshold,
                "solution_threshold": input.config.solution_threshold,
                "parent_shift": parent_shift,
                "parent_carried": input.parent_ann.is_some(),
                "parent_gates": gates,
            })
        );
        let mut gpu_handle = Gpu::open(device)?;
        let started = Instant::now();
        let outs = gpu_handle.run(
            &targets,
            control,
            output,
            input.config.advance_threshold,
            &jobs,
        )?;
        let elapsed = started.elapsed();
        if outs.len() != jobs.len() {
            bail!("short CUDA batch: {} != {}", outs.len(), jobs.len());
        }

        let mut admissible = Vec::new();
        let mut best: Option<usize> = None;
        for (index, out) in outs.iter().enumerate() {
            let better = match best {
                None => out.valid,
                Some(current) => {
                    let winner = &outs[current];
                    out.valid
                        && (out.shift > winner.shift
                            || (out.shift == winner.shift
                                && (out.error < winner.error
                                    || (out.error == winner.error
                                        && nonces[index].0 < nonces[current].0))))
                }
            };
            if better {
                best = Some(index);
            }
            if out.valid && admissible_now(out.shift, out.error) {
                admissible.push(index);
            }
        }

        // Profiling runs (`--no-verify`) never touch the scalar oracle; a
        // submission path always verifies admissible candidates.
        let mut verify: std::collections::BTreeSet<usize> = if options.verify {
            (0..options.verify_samples.min(outs.len())).collect()
        } else {
            std::collections::BTreeSet::new()
        };
        if options.verify {
            verify.extend(admissible.iter().copied());
        }
        let scores_le_4092 = outs
            .iter()
            .filter(|out| out.valid && out.error <= 4092)
            .count();
        let scores_le_4350 = outs
            .iter()
            .filter(|out| out.valid && out.error <= 4350)
            .count();
        for index in verify {
            let (offset, nonce) = &nonces[index];
            let scored = match input.anchor {
                Some(anchor) => engine.score_from_parent(
                    parent_ann,
                    parent_shift,
                    &input.pubkey,
                    nonce,
                    &anchor,
                    input.config.shift_limit,
                )?,
                None => engine.score(&input.pubkey, nonce)?,
            };
            let out = &outs[index];
            if out.error != scored.error
                || out.shift != scored.shift
                || out.valid != scored.valid
                || out.ann != scored.ann
            {
                bail!(
                    "GPU/oracle mismatch at offset {offset}: gpu(error={}, shift={}) oracle(error={}, shift={})",
                    out.error,
                    out.shift,
                    scored.error,
                    scored.shift
                );
            }
            println!(
                "{}",
                json!({
                    "event": "verified",
                    "offset": offset,
                    "nonce": hex::encode(nonce),
                    "score": out.error,
                    "shift": out.shift,
                    "ann_digest": out_digest(out),
                    "child_hash": format!("{:08x}", child_hash(&out.ann)),
                })
            );
        }

        if let Some(index) = best {
            let out = &outs[index];
            let (offset, nonce) = &nonces[index];
            println!(
                "{}",
                json!({
                    "event": "best",
                    "offset": offset,
                    "nonce": hex::encode(nonce),
                    "score": out.error,
                    "shift": out.shift,
                    "valid": out.valid,
                    "ticks": out.ticks,
                    "ann_digest": out_digest(out),
                    "child_hash": format!("{:08x}", child_hash(&out.ann)),
                    "admissible": admissible_now(out.shift, out.error),
                })
            );
            if let Some(directory) = &options.ann_out {
                std::fs::create_dir_all(directory).ok();
                let path = directory.join(format!("ann_{offset}.bin"));
                std::fs::write(&path, &out.ann)
                    .with_context(|| format!("cannot write {}", path.display()))?;
                println!(
                    "{}",
                    json!({
                        "event": "ann_saved",
                        "offset": offset,
                        "path": path.display().to_string(),
                    })
                );
            }
        }
        println!(
            "{}",
            json!({
                "event": "scan_done",
                "lease_id": input.lease_id,
                "walks": outs.len(),
                "seconds": elapsed.as_secs_f64(),
                "walks_per_sec": outs.len() as f64 / elapsed.as_secs_f64().max(1e-9),
                "admissible": admissible.len(),
                "best_error": best.map(|index| outs[index].error),
                "best_shift": best.map(|index| outs[index].shift),
                "scores_le_4092": scores_le_4092,
                "scores_le_4350": scores_le_4350,
                "parity": if options.verify { "verified" } else { "unverified-profile" },
            })
        );
        Ok(true)
    }

    pub fn search(options: &SearchOptions) -> Result<bool> {
        let device = options.gpus.first().copied().unwrap_or(0);
        if !options.leases.is_empty() {
            for path in &options.leases {
                if scan_lease(options, path, device)? {
                    return Ok(true);
                }
            }
            return Ok(true);
        }
        let devices = gpu::probe().map_err(|error| anyhow!(error))?;
        if devices.is_empty() {
            bail!("no CUDA device is available");
        }
        if !devices.iter().any(|info| info.index == device) {
            bail!("CUDA device {device} does not exist");
        }
        let mut engine = Engine::new(
            options.seed,
            &options.task,
            EngineKind::Scalar,
            options.engine_config,
        )?;
        let targets = engine.targets();
        let (control, output) = engine.control_output();
        let mut gpu = Gpu::open(device)?;
        let mut all_ok = true;

        if options.nonces.is_empty() {
            bail!("no nonce supplied");
        }
        if let Some((parent, parent_shift)) = &options.parent {
            validate_parent(parent)?;
            if *parent_shift > options.limit || options.limit > options.engine_config.shift_limit {
                bail!(
                    "parent shift {parent_shift} / limit {} exceed the configured shift limit {}",
                    options.limit,
                    options.engine_config.shift_limit
                );
            }
            if options.anchor.is_none() {
                bail!("a parent-child search needs the anchor tick digest");
            }
        }
        for nonce in &options.nonces {
            let ant = options.parent.is_some();
            if !is_canonical_nonce(nonce, ant) {
                bail!("nonce {} is not canonical", hex::encode(nonce));
            }
            let job = match (&options.parent, &options.anchor) {
                (Some((parent, parent_shift)), Some(anchor)) => job_for_parent(
                    &mut engine,
                    parent,
                    *parent_shift,
                    options.limit,
                    &options.pubkey,
                    nonce,
                    anchor,
                )?,
                (None, _) => {
                    job_for_root(&mut engine, &options.engine_config, &options.pubkey, nonce)?
                }
                _ => bail!("an anchored nonce needs both parent_ann and anchor"),
            };
            let started = Instant::now();
            let outs = gpu.run(
                &targets,
                control,
                output,
                options.engine_config.advance_threshold,
                std::slice::from_ref(&job),
            )?;
            let out = &outs[0];
            let elapsed = started.elapsed();

            let mut verified = false;
            let mut match_oracle = true;
            if options.verify {
                let scored = match (&options.parent, &options.anchor) {
                    (Some((parent, parent_shift)), Some(anchor)) => engine.score_from_parent(
                        parent,
                        *parent_shift,
                        &options.pubkey,
                        nonce,
                        anchor,
                        options.limit,
                    )?,
                    (None, _) => engine.score(&options.pubkey, nonce)?,
                    _ => bail!("an anchored nonce needs both parent_ann and anchor"),
                };
                verified = true;
                if let Err(error) = compare_out(out, &scored) {
                    match_oracle = false;
                    all_ok = false;
                    eprintln!("{error}");
                }
            }
            println!(
                "{}",
                json!({
                    "tool": "gpu-search",
                    "gpu": device,
                    "nonce": hex::encode(nonce),
                    "score": out.error,
                    "shift": out.shift,
                    "valid": out.valid,
                    "ticks": out.ticks,
                    "ann_digest": out_digest(out),
                    "child_hash": format!("{:08x}", child_hash(&out.ann)),
                    "ms": elapsed.as_millis(),
                    "verified": verified,
                    "match": match_oracle,
                })
            );
        }
        Ok(all_ok)
    }

    pub fn bench(options: &BenchOptions) -> Result<bool> {
        let devices = gpu::probe().map_err(|error| anyhow!(error))?;
        if devices.is_empty() {
            bail!("no CUDA device is available");
        }
        for device in &options.gpus {
            if !devices.iter().any(|info| info.index == *device) {
                bail!("CUDA device {device} does not exist");
            }
        }
        let dataset = vectors::load(&options.vectors)?;
        let mut mismatches = 0usize;
        let mut checked = 0usize;
        let started = Instant::now();
        let device = options.gpus[0];
        let batch = options.batch.max(1);
        let mut gpu = Gpu::open(device)?;
        match &dataset {
            Dataset::Standalone(rows) => {
                let selected: Vec<(usize, &StandaloneRow)> = if options.all {
                    rows.iter().enumerate().collect()
                } else {
                    rows.iter().enumerate().take(options.rows.max(1)).collect()
                };
                if selected.is_empty() {
                    bail!("no standalone rows selected");
                }
                let mut groups: Vec<StandaloneGroup<'_>> = Vec::new();
                for (index, row) in selected {
                    match groups.last_mut() {
                        Some((seed, group)) if *seed == row.seed => group.push((index, row)),
                        _ => groups.push((row.seed, vec![(index, row)])),
                    }
                }
                let mut oracle_budget = options.oracle;
                for (seed, group) in groups {
                    let mut engine = Engine::new(
                        seed,
                        &options.task,
                        EngineKind::Scalar,
                        options.engine_config,
                    )?;
                    let targets = engine.targets();
                    let (control, output) = engine.control_output();
                    for chunk in group.chunks(batch) {
                        let mut jobs = Vec::with_capacity(chunk.len());
                        for (_, row) in chunk {
                            jobs.push(job_for_root(
                                &mut engine,
                                &options.engine_config,
                                &row.pubkey,
                                &row.nonce,
                            )?);
                        }
                        let row_started = Instant::now();
                        let outs = gpu.run(
                            &targets,
                            control,
                            output,
                            options.engine_config.advance_threshold,
                            &jobs,
                        )?;
                        for ((index, row), out) in chunk.iter().zip(outs.iter()) {
                            let mut match_row = out.valid
                                && out.error == row.score
                                && row.shift.is_none_or(|shift| out.shift == shift);
                            let mut oracle_checked = false;
                            if oracle_budget > 0 {
                                oracle_budget -= 1;
                                let scored = engine.score(&row.pubkey, &row.nonce)?;
                                oracle_checked = true;
                                if compare_out(out, &scored).is_err() {
                                    match_row = false;
                                }
                            }
                            checked += 1;
                            if !match_row {
                                mismatches += 1;
                            }
                            println!(
                                "{}",
                                json!({
                                    "kind": "standalone",
                                    "row": index,
                                    "gpu": device,
                                    "expected_score": row.score,
                                    "score": out.error,
                                    "valid": out.valid,
                                    "expected_shift": row.shift,
                                    "shift": out.shift,
                                    "ann_digest": out_digest(out),
                                    "match": match_row,
                                    "oracle_checked": oracle_checked,
                                    "batch_ms": row_started.elapsed().as_millis(),
                                })
                            );
                        }
                    }
                }
            }
            Dataset::Ant(chains) => {
                let selected: Vec<(usize, &AntChain)> = match options.chain {
                    Some(id) => chains
                        .iter()
                        .enumerate()
                        .filter(|(_, chain)| chain.id == id)
                        .collect(),
                    None if options.all => chains.iter().enumerate().collect(),
                    None => chains
                        .iter()
                        .enumerate()
                        .take(options.rows.max(1))
                        .collect(),
                };
                if selected.is_empty() {
                    bail!("no ant chain matched the selection");
                }
                let mut groups: Vec<AntGroup<'_>> = Vec::new();
                for (index, chain) in selected {
                    let seed = chain
                        .nodes
                        .first()
                        .map(|node| node.seed)
                        .context("ant chain has no nodes")?;
                    match groups.last_mut() {
                        Some((current, group)) if *current == seed => group.push((index, chain)),
                        _ => groups.push((seed, vec![(index, chain)])),
                    }
                }
                struct ChainState<'a> {
                    id: u32,
                    global_index: usize,
                    nodes: &'a [crate::vectors::AntNode],
                    next: usize,
                    parent: Vec<u8>,
                    parent_shift: u32,
                    alive: bool,
                    checked: usize,
                    mismatches: usize,
                }
                for (seed, group) in groups {
                    let mut engine = Engine::new(
                        seed,
                        &options.task,
                        EngineKind::Scalar,
                        options.engine_config,
                    )?;
                    let targets = engine.targets();
                    let (control, output) = engine.control_output();
                    let mut states: Vec<ChainState<'_>> = group
                        .iter()
                        .map(|(index, chain)| {
                            let pubkey = chain
                                .nodes
                                .first()
                                .map(|node| node.pubkey)
                                .expect("chain has nodes");
                            ChainState {
                                id: chain.id,
                                global_index: *index,
                                nodes: &chain.nodes,
                                next: 0,
                                parent: engine.root_ann(&pubkey),
                                parent_shift: 0,
                                alive: true,
                                checked: 0,
                                mismatches: 0,
                            }
                        })
                        .collect();

                    loop {
                        let mut jobs = Vec::new();
                        let mut active: Vec<usize> = Vec::new();
                        for (slot, state) in states.iter().enumerate() {
                            if !state.alive || state.next >= state.nodes.len() {
                                continue;
                            }
                            let node = &state.nodes[state.next];
                            jobs.push(job_for_parent(
                                &mut engine,
                                &state.parent,
                                state.parent_shift,
                                options.engine_config.shift_limit,
                                &node.pubkey,
                                &node.nonce,
                                &node.anchor,
                            )?);
                            active.push(slot);
                        }
                        if jobs.is_empty() {
                            break;
                        }
                        let wave_started = Instant::now();
                        let outs = gpu.run(
                            &targets,
                            control,
                            output,
                            options.engine_config.advance_threshold,
                            &jobs,
                        )?;
                        for (slot, out) in active.into_iter().zip(outs.iter()) {
                            let state = &mut states[slot];
                            let nodes = state.nodes;
                            let node = &nodes[state.next];
                            let expected_hash = node
                                .child_hash
                                .map(|expected| child_hash(&out.ann) == expected)
                                .unwrap_or(false);
                            let expected_rating = out.valid
                                && out.error == node.score
                                && node.shift.is_none_or(|shift| out.shift == shift);
                            let mut match_row = expected_hash && expected_rating;
                            let mut oracle_mismatch = false;
                            if state.global_index < options.oracle {
                                let scored = engine.score_from_parent(
                                    &state.parent,
                                    state.parent_shift,
                                    &node.pubkey,
                                    &node.nonce,
                                    &node.anchor,
                                    options.engine_config.shift_limit,
                                )?;
                                if compare_out(out, &scored).is_err() {
                                    oracle_mismatch = true;
                                    match_row = false;
                                }
                            }
                            checked += 1;
                            state.checked += 1;
                            if !match_row {
                                mismatches += 1;
                                state.mismatches += 1;
                                eprintln!(
                                    "chain {} depth {} mismatch: gpu score={} shift={} hash={:08x} expected score={} shift={:?} hash={} oracle_mismatch={}",
                                    state.id,
                                    node.depth,
                                    out.error,
                                    out.shift,
                                    child_hash(&out.ann),
                                    node.score,
                                    node.shift,
                                    node.child_hash
                                        .map(|hash| format!("{hash:08x}"))
                                        .unwrap_or_else(|| "missing".to_string()),
                                    oracle_mismatch
                                );
                            }
                            if out.valid && expected_hash {
                                state.parent = out.ann.clone();
                                state.parent_shift = out.shift;
                                state.next += 1;
                            } else {
                                state.alive = false;
                            }
                        }
                        println!(
                            "{}",
                            json!({
                                "event": "ant_wave",
                                "gpu": device,
                                "chains": jobs.len(),
                                "ms": wave_started.elapsed().as_millis(),
                            })
                        );
                    }
                    for state in &states {
                        println!(
                            "{}",
                            json!({
                                "kind": "ant",
                                "chain": state.id,
                                "gpu": device,
                                "nodes": state.checked,
                                "of": state.nodes.len(),
                                "mismatches": state.mismatches,
                                "oracle_checked": state.global_index < options.oracle,
                            })
                        );
                    }
                }
            }
        }

        let parity_ok = mismatches == 0;
        println!(
            "{}",
            json!({
                "check": "gpu-bench",
                "dataset": dataset.label(),
                "gpus": options.gpus,
                "rows": checked,
                "mismatches": mismatches,
                "parity_ok": parity_ok,
                "wall_ms": started.elapsed().as_millis(),
            })
        );
        if !parity_ok {
            return Ok(false);
        }

        if options.walks > 0 && !throughput(options, &devices)? {
            return Ok(false);
        }
        Ok(true)
    }

    fn synthetic_jobs(options: &BenchOptions) -> Result<SyntheticJobs> {
        let dataset = vectors::load(&options.vectors)?;
        let Dataset::Standalone(rows) = dataset else {
            bail!("throughput benchmark needs a standalone vector file for its seed");
        };
        let row = rows.first().context("no vector rows")?;
        let seed = options.bench_seed.unwrap_or(row.seed);
        let pubkey = options.bench_pubkey.unwrap_or(row.pubkey);
        let mut engine = Engine::new(
            seed,
            &options.task,
            EngineKind::Scalar,
            options.engine_config,
        )?;
        let root = engine.root_ann(&pubkey);
        let mut jobs = Vec::with_capacity(options.walks);
        let mut nonces = Vec::with_capacity(options.walks);
        for index in 0..options.walks {
            let mut nonce = [0u8; 32];
            nonce[0] = 1;
            let l = (index % 10 + 1) as u8;
            nonce[1] = l | (2 << 4);
            nonce[2] = 0;
            nonce[24..].copy_from_slice(&(index as u64).to_be_bytes());
            let seeds = engine.mutation_seeds(&pubkey, &nonce, None);
            jobs.push(Job::new(
                &root,
                seeds,
                options.engine_config.shift_limit,
                0,
                u32::from(l),
                0,
                2,
            )?);
            nonces.push(nonce);
        }
        Ok((engine, pubkey, jobs, nonces))
    }

    fn throughput(options: &BenchOptions, _devices: &[DeviceInfo]) -> Result<bool> {
        let (mut engine, pubkey, jobs, nonces) = synthetic_jobs(options)?;
        let targets = engine.targets();
        let (control, output) = engine.control_output();
        let threshold = options.engine_config.advance_threshold;
        let jobs = Arc::new(jobs);
        let targets = Arc::new(targets);
        let gpus = options.gpus.clone();
        let rounds = options.rounds.max(1);
        let chunk = jobs.len().div_ceil(gpus.len()).max(1);
        let per_device: Vec<(usize, usize, f64)> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (slot, device) in gpus.iter().enumerate() {
                let jobs = Arc::clone(&jobs);
                let targets = Arc::clone(&targets);
                let start = slot * chunk;
                let end = ((slot + 1) * chunk).min(jobs.len());
                if start >= end {
                    continue;
                }
                handles.push(scope.spawn(move || -> Result<(usize, usize, f64)> {
                    let mut gpu = Gpu::open(*device)?;
                    let slice = &jobs[start..end];
                    // Warm up JIT/context, then measure.
                    let _ = gpu.run(&targets, control, output, threshold, &slice[..1])?;
                    let started = Instant::now();
                    for _ in 0..rounds {
                        let outs = gpu.run(&targets, control, output, threshold, slice)?;
                        if outs.len() != slice.len() {
                            bail!("short CUDA result batch");
                        }
                    }
                    let elapsed = started.elapsed().as_secs_f64();
                    Ok((*device, slice.len() * rounds, elapsed))
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("GPU benchmark worker panicked"))
                .collect::<Result<Vec<_>>>()
                .unwrap_or_else(|error| panic!("{error}"))
        });
        let mut total_walks = 0usize;
        let mut max_seconds = 0.0f64;
        for (device, walks, seconds) in &per_device {
            total_walks += walks;
            max_seconds = max_seconds.max(*seconds);
            println!(
                "{}",
                json!({
                    "event": "gpu_throughput",
                    "gpu": device,
                    "walks": walks,
                    "seconds": *seconds,
                    "walks_per_sec": *walks as f64 / seconds.max(1e-9),
                })
            );
        }
        // A batch only finishes when every device does; report both the
        // aggregate and the slowest-device rate.
        println!(
            "{}",
            json!({
                "event": "gpu_throughput_total",
                "gpus": gpus,
                "walks": total_walks,
                "seconds": max_seconds,
                "walks_per_sec": total_walks as f64 / max_seconds.max(1e-9),
                "nonces": nonces.len(),
            })
        );
        // Parity-gate a couple of the measured walks before trusting the rate.
        let mut gpu = Gpu::open(gpus[0])?;
        for (index, job) in jobs.iter().enumerate().take(2) {
            let out = &gpu.run(
                &targets,
                control,
                output,
                threshold,
                std::slice::from_ref(job),
            )?[0];
            let scored = engine.score(&pubkey, &nonces[index])?;
            compare_out(out, &scored)?;
        }
        Ok(true)
    }
}

pub use imp::{bench, search};

#[cfg(feature = "cuda")]
pub use imp::{job_for_parent, job_for_root};

pub use imp::parse_gpus;

/// Resolve the miner's device plan. `--device gpu`/`both` fail when CUDA is not
/// usable; `auto` reports a fallback reason and mines on CPU.
#[cfg(feature = "cuda")]
pub fn resolve_devices(mode: DeviceMode, requested: &[usize]) -> anyhow::Result<ResolvedDevices> {
    devices::resolve(mode, requested)
}

#[cfg(not(feature = "cuda"))]
pub fn resolve_devices(mode: DeviceMode, requested: &[usize]) -> anyhow::Result<ResolvedDevices> {
    if !requested.is_empty() && mode != DeviceMode::Auto {
        anyhow::bail!("--gpu requires the `cuda` feature; this binary was built without CUDA");
    }
    imp::resolve_devices(mode)
}

#[cfg(test)]
mod tests {
    use super::DeviceMode;
    #[cfg(not(feature = "cuda"))]
    use super::resolve_devices;

    #[test]
    fn resolved_plans_report_an_effective_device_mode() {
        use super::effective_device_mode;
        assert_eq!(effective_device_mode(false, true), "cpu");
        assert_eq!(effective_device_mode(false, false), "cpu");
        assert_eq!(effective_device_mode(true, true), "both");
        assert_eq!(effective_device_mode(true, false), "gpu");
    }

    #[test]
    fn device_modes_parse_from_cli_values() {
        for (text, expected) in [
            ("auto", DeviceMode::Auto),
            ("cpu", DeviceMode::Cpu),
            ("gpu", DeviceMode::Gpu),
            ("both", DeviceMode::Both),
        ] {
            assert_eq!(text.parse::<DeviceMode>().unwrap(), expected);
        }
        assert!("cuda".parse::<DeviceMode>().is_err());
    }

    #[cfg(not(feature = "cuda"))]
    #[test]
    fn cpu_only_build_never_silently_claims_gpu_support() {
        // auto falls back to CPU and says why.
        let devices = resolve_devices(DeviceMode::Auto, &[]).unwrap();
        assert!(devices.gpus.is_empty());
        assert!(devices.fallback_reason.is_some());
        // An explicit GPU request is a hard error in a CPU-only binary.
        assert!(resolve_devices(DeviceMode::Gpu, &[]).is_err());
        assert!(resolve_devices(DeviceMode::Both, &[]).is_err());
        assert!(
            resolve_devices(DeviceMode::Cpu, &[])
                .unwrap()
                .gpus
                .is_empty()
        );
    }
}
