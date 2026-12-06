//! Exact scalar/GPU parity harness for the two structural cases named by the
//! kernel design: the recovered 4067 child (lease offsets 0, 1 and 6600) and a
//! root L10K36 bootstrap child.
//!
//! Every case runs the scalar oracle, the measured byte-neuron kernel and the
//! bit-sliced prototype on the same job, then compares error, shift, valid and
//! the full 34,816-byte network. The prototype is never accepted on a score
//! subset.
//!
//! Run with:
//! `GLYPH_POOL_4067_DIR=/tmp CUDA_VISIBLE_DEVICES=6 \
//!  cargo test --release --features cuda gpu::parity -- --nocapture`
//!
//! The tests skip cleanly when the fixtures or a CUDA device are absent.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::gpu::{Gpu, KernelVariant};
use crate::gpu_cmd::job_for_parent;
use crate::scoring::{
    ANN_BYTES, Engine, EngineConfig, EngineKind, Scored, WINDOW_WIDTH, ann_digest,
    is_canonical_nonce,
};
use crate::vectors::{self, Dataset};

use super::Out;

/// Directory holding the recovered-child fixtures. Overridable so the harness
/// does not bake in a workstation path.
pub const FIXTURE_ENV: &str = "GLYPH_POOL_4067_DIR";

fn fixture_dir() -> Option<PathBuf> {
    let dir = std::env::var_os(FIXTURE_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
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

#[cfg(test)]
fn device() -> Option<usize> {
    match crate::gpu::probe() {
        Ok(devices) => devices.first().map(|info| info.index),
        Err(reason) => {
            eprintln!("skip: CUDA is not usable: {reason}");
            None
        }
    }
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
/// prototype; require every representation to agree on the full network.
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

/// Recovered 4067 child at lease offsets 0, 1 and 6600. Offset 6600 is the
/// recorded nonce and must reproduce the recovered network; the other offsets
/// only have to match the scalar oracle.
pub fn recovered_child(device: usize) -> Result<()> {
    let dir = fixture_dir()
        .ok_or_else(|| anyhow::anyhow!("recovered 4067 fixtures not found; set {FIXTURE_ENV}"))?;
    let seed = hex32(&dir.join("seed.hex"))?;
    let pubkey = hex32(&dir.join("pubkey.hex"))?;
    let base_nonce = hex32(&dir.join("nonce.hex"))?;
    let anchor = hex32(&dir.join("anchor.hex"))?;
    let parent = hex_bytes(&dir.join("parent4067.hex"), ANN_BYTES)?;
    let recovered = hex_bytes(&dir.join("ann4067_recovered.hex"), ANN_BYTES)?;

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
    let required = WINDOW_WIDTH + shift_limit as usize;
    if targets.len() < required {
        bail!("task targets are {} bytes, need {required}", targets.len());
    }
    let targets = &targets[..required];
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

    for offset in [0u64, 1, 6600] {
        let mut nonce = base_nonce;
        nonce[24..].copy_from_slice(&offset.to_be_bytes());
        if !is_canonical_nonce(&nonce, true) {
            bail!("offset {offset} does not produce a canonical child nonce");
        }
        let expect = (offset == 6600).then_some((recovered.as_slice(), 4067u32));
        run_case(
            &format!("recovered-4067 offset {offset} shift 0"),
            &mut engine,
            &mut baseline,
            &mut sliced,
            &gpu_targets,
            control,
            output,
            config.advance_threshold,
            &parent,
            0,
            &pubkey,
            &nonce,
            &anchor,
            shift_limit,
            expect,
        )?;
    }

    // The recorded offset is also replayed at a nonzero parent shift, and with
    // L1/K0 (no bootstrap arm), so parity does not depend on one nonce shape.
    let mut l1k0 = base_nonce;
    l1k0[1] = (l1k0[1] & 0xF0) | 1;
    l1k0[2] = 0;
    if !is_canonical_nonce(&l1k0, true) {
        bail!("constructed L1K0 nonce is not canonical for an anchored child");
    }
    for (label, nonce, parent_shift) in [
        ("recovered-4067 offset 6600 shift 7", base_nonce, 7u32),
        ("recovered-4067 L1K0 offset 6600 shift 0", l1k0, 0u32),
        ("recovered-4067 L1K0 offset 6600 shift 7", l1k0, 7u32),
    ] {
        run_case(
            label,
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
            None,
        )?;
    }
    Ok(())
}

/// Root bootstrap child with L=10 and K=36. K36 is canonical only for an
/// anchored child, so the walk starts from the derived root network and the
/// first row's seed acts as the anchor.
pub fn root_l10_k36(device: usize) -> Result<()> {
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
    run_case(
        "root L10K36",
        &mut engine,
        &mut baseline,
        &mut sliced,
        &targets,
        control,
        output,
        config.advance_threshold,
        &root,
        0,
        &row.pubkey,
        &nonce,
        &anchor,
        config.shift_limit,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_child_full_ann_parity() {
        if fixture_dir().is_none() {
            eprintln!("skip: recovered 4067 fixtures absent");
            return;
        }
        let Some(device) = device() else {
            return;
        };
        recovered_child(device).expect("recovered 4067 parity");
    }

    #[test]
    fn root_l10_k36_full_ann_parity() {
        if vectors::testdata_dir().is_none() {
            eprintln!("skip: reference vectors absent");
            return;
        }
        let Some(device) = device() else {
            return;
        };
        root_l10_k36(device).expect("root L10K36 parity");
    }
}
