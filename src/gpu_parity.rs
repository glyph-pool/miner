//! Exact scalar/GPU parity gate for the two structural cases named by the
//! kernel design: the recovered 4067 child (lease offsets 0, 1 and 6600) and a
//! root L10K36 bootstrap child.
//!
//! Every case runs the scalar oracle, the measured byte-neuron kernel and the
//! bit-sliced prototype on the same job, then compares error, shift, valid and
//! the full 34,816-byte network. The prototype is never accepted on a score
//! subset.
//!
//! Fixtures live in `tests/data/gpu/recovered_4067`; `GLYPH_POOL_4067_DIR`
//! overrides that directory for an out-of-tree replay. Set
//! `GLYPH_POOL_GPU_PARITY_REQUIRED=1` to turn a missing fixture or CUDA device
//! into a failure instead of a skip. A run that executes zero cases always
//! fails.
//!
//! Run with:
//! `CUDA_VISIBLE_DEVICES=6 cargo test --release --features cuda gpu::parity -- --nocapture`
//!
//! The tick-mapping check is a host-only test and never touches a device.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::gpu::{Gpu, KernelVariant};
use crate::gpu_cmd::job_for_parent;
use crate::scoring::{
    ANN_BYTES, Engine, EngineConfig, EngineKind, Scored, WINDOW_WIDTH, ann_digest,
    is_canonical_nonce, nonce_l, nonce_mode,
};
use crate::vectors::{self, Dataset};

use super::Out;

/// Optional override for the fixture directory. The checked-in directory is
/// the default, so a normal run has no `/tmp` dependency.
pub const FIXTURE_ENV: &str = "GLYPH_POOL_4067_DIR";
/// When set to `1`, absent fixtures or a device fail the test instead of
/// skipping it.
pub const REQUIRED_ENV: &str = "GLYPH_POOL_GPU_PARITY_REQUIRED";

fn repo_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/gpu/recovered_4067")
}

fn fixture_dir() -> Option<PathBuf> {
    let dir = std::env::var_os(FIXTURE_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(repo_fixture_dir);
    let required = [
        "seed.hex",
        "pubkey.hex",
        "nonce.hex",
        "anchor.hex",
        "parent4067.hex",
        "ann4067_recovered.hex",
        "task92935643.json",
    ];
    if required.iter().all(|name| dir.join(name).is_file()) {
        Some(dir)
    } else {
        None
    }
}

/// Whether this run must fail closed instead of skipping absent inputs.
pub fn required() -> bool {
    std::env::var(REQUIRED_ENV).is_ok_and(|value| value.trim() == "1")
}

fn hex32(path: &Path) -> Result<[u8; 32]> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let bytes =
        hex::decode(raw.trim()).with_context(|| format!("invalid hex in {}", path.display()))?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("{} is not 32 bytes", path.display()))?;
    Ok(bytes)
}

fn hex_bytes(path: &Path, len: usize) -> Result<Vec<u8>> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let bytes =
        hex::decode(raw.trim()).with_context(|| format!("invalid hex in {}", path.display()))?;
    if bytes.len() != len {
        bail!(
            "{} holds {} bytes, expected {len}",
            path.display(),
            bytes.len()
        );
    }
    Ok(bytes)
}

fn digest(ann: &[u8]) -> String {
    hex::encode(ann_digest(ann))
}

/// Compare one GPU result with the scalar oracle, byte for byte.
fn compare(label: &str, variant: KernelVariant, out: &Out, oracle: &Scored) -> Result<()> {
    if out.error != oracle.error
        || out.shift != oracle.shift
        || out.valid != oracle.valid
        || out.ann != oracle.ann
    {
        bail!(
            "{label} [{}]: GPU differs from the scalar oracle: gpu(error={}, shift={}, valid={}, \
             ann={}) oracle(error={}, shift={}, valid={}, ann={})",
            variant.label(),
            out.error,
            out.shift,
            out.valid,
            digest(&out.ann),
            oracle.error,
            oracle.shift,
            oracle.valid,
            digest(&oracle.ann),
        );
    }
    Ok(())
}

/// Run one job through the scalar engine, the baseline kernel and the
/// prototype; require every representation to agree on the full network and
/// on the tick stream.
#[allow(clippy::too_many_arguments)]
fn run_case(
    label: &str,
    engine: &mut Engine,
    baseline: &mut Gpu,
    sliced: &mut Gpu,
    targets: &[u8],
    control: u32,
    output: u32,
    advance_threshold: u32,
    parent: &[u8],
    parent_shift: u32,
    pubkey: &[u8; 32],
    nonce: &[u8; 32],
    anchor: &[u8; 32],
    limit: u32,
    expect: Option<(&[u8], u32)>,
) -> Result<()> {
    let oracle = engine.score_from_parent(parent, parent_shift, pubkey, nonce, anchor, limit)?;
    let job = job_for_parent(engine, parent, parent_shift, limit, pubkey, nonce, anchor)?;

    let run = |gpu: &mut Gpu| -> Result<Out> {
        Ok(gpu
            .run(
                targets,
                control,
                output,
                advance_threshold,
                std::slice::from_ref(&job),
            )?
            .remove(0))
    };
    let byte_out = run(baseline)?;
    let byte_again = run(baseline)?;
    let sliced_out = run(sliced)?;
    let sliced_again = run(sliced)?;

    compare(label, KernelVariant::ByteNeuron, &byte_out, &oracle)?;
    compare(label, KernelVariant::ByteNeuron, &byte_again, &oracle)?;
    compare(label, KernelVariant::BitSliced, &sliced_out, &oracle)?;
    compare(label, KernelVariant::BitSliced, &sliced_again, &oracle)?;
    for (variant, first, again) in [
        (KernelVariant::ByteNeuron, &byte_out, &byte_again),
        (KernelVariant::BitSliced, &sliced_out, &sliced_again),
    ] {
        if first.ann != again.ann
            || first.error != again.error
            || first.shift != again.shift
            || first.ticks != again.ticks
        {
            bail!(
                "{label} [{}]: repeated launches are not deterministic",
                variant.label()
            );
        }
    }
    if byte_out.ticks != sliced_out.ticks {
        bail!(
            "{label}: tick streams differ (byte-neuron {}, bit-sliced {})",
            byte_out.ticks,
            sliced_out.ticks
        );
    }
    if let Some((network, error)) = expect {
        if oracle.ann != network || oracle.error != error {
            bail!(
                "{label}: scalar oracle did not reproduce the recovered network \
                 (error={}, expected {error})",
                oracle.error
            );
        }
        if sliced_out.ann != network || sliced_out.error != error {
            bail!(
                "{label}: bit-sliced kernel did not reproduce the recovered network \
                 (error={}, expected {error})",
                sliced_out.error
            );
        }
    }
    eprintln!(
        "{label}: PASS error={} shift={} valid={} ann={}",
        oracle.error,
        oracle.shift,
        oracle.valid,
        digest(&oracle.ann)
    );
    Ok(())
}

/// Recovered 4067 child. The fixture nonce must be the recorded L1K1 nonce at
/// lease offset 6600; offsets 0, 1 and 6600 run at parent shifts 0 and 7, and
/// the recorded offset also runs as L1K0. Only offset 6600 at shift 0 must
/// reproduce the recovered network.
pub fn recovered_child(device: usize) -> Result<usize> {
    let dir = fixture_dir()
        .ok_or_else(|| anyhow::anyhow!("recovered 4067 fixtures not found; set {FIXTURE_ENV}"))?;
    let seed = hex32(&dir.join("seed.hex"))?;
    let pubkey = hex32(&dir.join("pubkey.hex"))?;
    let base_nonce = hex32(&dir.join("nonce.hex"))?;
    let anchor = hex32(&dir.join("anchor.hex"))?;
    let parent = hex_bytes(&dir.join("parent4067.hex"), ANN_BYTES)?;
    let recovered = hex_bytes(&dir.join("ann4067_recovered.hex"), ANN_BYTES)?;

    if nonce_l(&base_nonce) != 1 || nonce_mode(&base_nonce) != 2 || base_nonce[2] != 1 {
        bail!(
            "recovered fixture nonce is not L1K1: L={} mode={} K={}",
            nonce_l(&base_nonce),
            nonce_mode(&base_nonce),
            base_nonce[2]
        );
    }
    let recorded_offset = u64::from_be_bytes(
        base_nonce[24..]
            .try_into()
            .expect("the nonce tail is eight bytes"),
    );
    if recorded_offset != 6600 {
        bail!("recovered fixture nonce encodes offset {recorded_offset}, expected 6600");
    }

    let task: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("task92935643.json"))
            .context("cannot read the recovered task snapshot")?,
    )?;
    let shift_limit = task["shiftLimit"]
        .as_u64()
        .context("task snapshot has no shiftLimit")? as u32;
    let bits = task["targets"]
        .as_str()
        .context("task snapshot has no targets")?;
    let targets: Vec<u8> = bits.bytes().map(|byte| byte - b'0').collect();
    let needed = WINDOW_WIDTH + shift_limit as usize;
    if targets.len() < needed {
        bail!("task targets are {} bytes, need {needed}", targets.len());
    }
    let targets = &targets[..needed];
    let config = EngineConfig {
        advance_threshold: 3504,
        population: 1024,
        solution_threshold: 4350,
        shift_limit,
    };
    let mut engine = Engine::from_targets(seed, targets, EngineKind::Scalar, config)?;
    let gpu_targets = engine.targets();
    let (control, output) = engine.control_output();

    let mut baseline = Gpu::open_variant(device, KernelVariant::ByteNeuron)?;
    let mut sliced = Gpu::open_variant(device, KernelVariant::BitSliced)?;
    let mut cases = 0usize;

    let mut l1k0 = base_nonce;
    l1k0[1] = (l1k0[1] & 0xF0) | 1;
    l1k0[2] = 0;
    if !is_canonical_nonce(&l1k0, true) {
        bail!("constructed L1K0 nonce is not canonical for an anchored child");
    }

    for offset in [0u64, 1, 6600] {
        let mut nonce = base_nonce;
        nonce[24..].copy_from_slice(&offset.to_be_bytes());
        if !is_canonical_nonce(&nonce, true) {
            bail!("offset {offset} does not produce a canonical child nonce");
        }
        for parent_shift in [0u32, 7] {
            let expect =
                (offset == 6600 && parent_shift == 0).then_some((recovered.as_slice(), 4067u32));
            run_case(
                &format!("recovered-4067 L1K1 offset {offset} shift {parent_shift}"),
                &mut engine,
                &mut baseline,
                &mut sliced,
                &gpu_targets,
                control,
                output,
                config.advance_threshold,
                &parent,
                parent_shift,
                &pubkey,
                &nonce,
                &anchor,
                shift_limit,
                expect,
            )?;
            cases += 1;
        }
    }

    for parent_shift in [0u32, 7] {
        run_case(
            &format!("recovered-4067 L1K0 offset 6600 shift {parent_shift}"),
            &mut engine,
            &mut baseline,
            &mut sliced,
            &gpu_targets,
            control,
            output,
            config.advance_threshold,
            &parent,
            parent_shift,
            &pubkey,
            &l1k0,
            &anchor,
            shift_limit,
            None,
        )?;
        cases += 1;
    }
    if cases == 0 {
        bail!("recovered 4067 parity ran zero cases");
    }
    Ok(cases)
}

/// Root bootstrap child with L=10 and K=36. K36 is canonical only for an
/// anchored child, so the walk starts from the derived root network and the
/// first row's seed acts as the anchor. Parent shifts 0 and 7 both run.
pub fn root_l10_k36(device: usize) -> Result<usize> {
    let dir = vectors::testdata_dir()
        .ok_or_else(|| anyhow::anyhow!("reference vectors not present; set GLYPH_POOL_TESTDATA"))?;
    let dataset = vectors::load(&dir.join("gt_production.csv"))?;
    let Dataset::Standalone(rows) = dataset else {
        bail!("expected standalone rows");
    };
    let row = rows.first().context("no standalone rows")?;
    let config = EngineConfig::default();
    let mut engine = Engine::new(
        row.seed,
        &dir.join("bpp9000.task"),
        EngineKind::Scalar,
        config,
    )?;
    let root = engine.root_ann(&row.pubkey);

    let mut nonce = row.nonce;
    nonce[0] = 1;
    nonce[1] = (nonce[1] & 0xF0) | 10;
    nonce[2] = 36;
    if !is_canonical_nonce(&nonce, true) {
        bail!("constructed L10K36 nonce is not canonical for an anchored child");
    }
    let anchor = row.seed;
    let targets = engine.targets();
    let (control, output) = engine.control_output();

    let mut baseline = Gpu::open_variant(device, KernelVariant::ByteNeuron)?;
    let mut sliced = Gpu::open_variant(device, KernelVariant::BitSliced)?;
    let mut cases = 0usize;
    for parent_shift in [0u32, 7] {
        run_case(
            &format!("root L10K36 shift {parent_shift}"),
            &mut engine,
            &mut baseline,
            &mut sliced,
            &targets,
            control,
            output,
            config.advance_threshold,
            &root,
            parent_shift,
            &row.pubkey,
            &nonce,
            &anchor,
            config.shift_limit,
            None,
        )?;
        cases += 1;
    }
    if cases == 0 {
        bail!("root L10K36 parity ran zero cases");
    }
    Ok(cases)
}

#[cfg(test)]
fn fixture_or_skip() -> Option<PathBuf> {
    match fixture_dir() {
        Some(dir) => Some(dir),
        None => {
            assert!(
                !required(),
                "{} = 1, but the recovered fixtures are missing at {}",
                REQUIRED_ENV,
                repo_fixture_dir().display()
            );
            eprintln!("skip: recovered 4067 fixtures absent");
            None
        }
    }
}

#[cfg(test)]
fn vectors_or_skip() -> Option<PathBuf> {
    match vectors::testdata_dir() {
        Some(dir) => Some(dir),
        None => {
            assert!(
                !required(),
                "{} = 1, but the reference vectors are missing",
                REQUIRED_ENV
            );
            eprintln!("skip: reference vectors absent");
            None
        }
    }
}

#[cfg(test)]
fn device_or_skip() -> Option<usize> {
    match crate::gpu::probe() {
        Ok(devices) if !devices.is_empty() => Some(devices[0].index),
        Ok(_) => {
            assert!(
                !required(),
                "{} = 1, but no CUDA device is present",
                REQUIRED_ENV
            );
            eprintln!("skip: no CUDA device is present");
            None
        }
        Err(reason) => {
            assert!(
                !required(),
                "{} = 1, but CUDA is not usable: {reason}",
                REQUIRED_ENV
            );
            eprintln!("skip: CUDA is not usable: {reason}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_child_full_ann_parity() {
        if fixture_or_skip().is_none() {
            return;
        }
        let Some(device) = device_or_skip() else {
            return;
        };
        let cases = recovered_child(device).expect("recovered 4067 parity");
        assert!(cases > 0, "parity ran zero cases");
    }

    #[test]
    fn root_l10_k36_full_ann_parity() {
        if vectors_or_skip().is_none() {
            return;
        }
        let Some(device) = device_or_skip() else {
            return;
        };
        let cases = root_l10_k36(device).expect("root L10K36 parity");
        assert!(cases > 0, "parity ran zero cases");
    }

    /// Host-only check that the bit-plane/ballot mapping used by the kernel
    /// computes the same trits as the scalar slot rule. No device or fixture is
    /// involved, so this test stays green on a CPU-only runner.
    #[test]
    fn bitsliced_tick_mapping_matches_scalar_on_cpu() {
        const POPULATION: usize = 1024;
        const PLANE_WORDS: usize = POPULATION / 32;

        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for trial in 0..64 {
            let mut wiring = [[0usize; 3]; POPULATION];
            for neuron in &mut wiring {
                for slot in neuron {
                    *slot = (next() as usize) % POPULATION;
                }
            }
            let mut lut = [0u64; POPULATION];
            for entry in &mut lut {
                *entry = next();
            }
            let mut state = [0u8; POPULATION];
            for trit in &mut state {
                *trit = (next() % 3) as u8;
            }

            let mut scalar = [0u8; POPULATION];
            for n in 0..POPULATION {
                let t0 = state[wiring[n][0]] as usize;
                let t1 = state[wiring[n][1]] as usize;
                let t2 = state[wiring[n][2]] as usize;
                let slot = t0 + 3 * t1 + 9 * t2;
                scalar[n] = ((lut[n] >> (2 * slot)) & 3) as u8;
            }

            let mut plane1 = [0u32; PLANE_WORDS];
            let mut plane2 = [0u32; PLANE_WORDS];
            for (n, &trit) in state.iter().enumerate() {
                match trit {
                    1 => plane1[n >> 5] |= 1 << (n & 31),
                    2 => plane2[n >> 5] |= 1 << (n & 31),
                    _ => {}
                }
            }

            let mut got = [0u8; POPULATION];
            for pass in 0..4usize {
                for warp in 0..8usize {
                    let word = pass * 8 + warp;
                    for lane in 0..32usize {
                        let n = pass * 256 + warp * 32 + lane;
                        let trit_at = |source: usize| -> u8 {
                            let shift = source & 31;
                            (((plane1[source >> 5] >> shift) & 1)
                                | (((plane2[source >> 5] >> shift) & 1) << 1))
                                as u8
                        };
                        let t0 = trit_at(wiring[n][0]) as usize;
                        let t1 = trit_at(wiring[n][1]) as usize;
                        let t2 = trit_at(wiring[n][2]) as usize;
                        let slot = t0 + 3 * t1 + 9 * t2;
                        let trit = ((lut[n] >> (2 * slot)) & 3) as u32;
                        got[word * 32 + lane] = trit as u8;
                    }
                }
            }
            let mismatched = (0..POPULATION).find(|&n| got[n] != scalar[n]);
            assert!(
                mismatched.is_none(),
                "trial {trial}: bit-sliced mapping differs at neuron {}",
                mismatched.unwrap()
            );
        }
    }
}
