//! Lease-side GPU batch dispatch shared by the miner and the tools.
//!
//! The caller derives the parent network and mutation seeds with the CPU engine
//! and hands over plain data, so this module is feature-independent: without the
//! `cuda` feature `execute` reports that no GPU backend is compiled in.

use crate::scoring::MUTATION_SEEDS;
use std::sync::Arc;

/// A candidate walk in plain data form.
#[derive(Clone, Debug)]
pub struct JobSpec {
    pub ann: Vec<u8>,
    pub seeds: Vec<u64>,
    pub shift_limit: u32,
    pub parent_shift: u32,
    pub l: u32,
    pub k: u32,
    pub mode: u32,
}

/// One claimed nonce and its walk description.
#[derive(Clone, Debug)]
pub struct BatchEntry {
    pub offset: u64,
    pub nonce: [u8; 32],
    pub job: JobSpec,
}

/// Everything one device needs for one kernel launch.
#[derive(Clone, Debug)]
pub struct Batch {
    pub device: usize,
    pub targets: Vec<u8>,
    pub control: u32,
    pub output: u32,
    pub advance_threshold: u32,
    pub entries: Vec<BatchEntry>,
}

/// One completed walk.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub device: usize,
    pub offset: u64,
    pub nonce: [u8; 32],
    pub error: u32,
    pub shift: u32,
    pub valid: bool,
    pub ticks: u64,
    pub ann: Vec<u8>,
}

impl JobSpec {
    pub fn new(
        ann: &[u8],
        seeds: &[u64],
        shift_limit: u32,
        parent_shift: u32,
        l: u32,
        k: u32,
        mode: u32,
    ) -> Result<Self, String> {
        if seeds.len() != MUTATION_SEEDS {
            return Err(format!(
                "job needs {MUTATION_SEEDS} mutation seeds, got {}",
                seeds.len()
            ));
        }
        if l == 0 || l > 10 {
            return Err(format!("job L must be in 1..=10, got {l}"));
        }
        Ok(Self {
            ann: ann.to_vec(),
            seeds: seeds.to_vec(),
            shift_limit,
            parent_shift,
            l,
            k,
            mode,
        })
    }
}

/// Progress line for one device batch.
#[derive(Clone, Debug)]
pub struct DeviceProgress {
    pub device: usize,
    pub walks: usize,
    pub done: bool,
    pub elapsed_ms: u128,
}

#[cfg(feature = "cuda")]
pub fn execute(
    batches: Vec<Batch>,
    progress: Option<Arc<dyn Fn(DeviceProgress) + Send + Sync>>,
) -> Result<Vec<Outcome>, String> {
    use crate::gpu::{Gpu, Job};
    use std::time::Instant;

    let outcomes = std::thread::scope(|scope| -> Result<Vec<Outcome>, String> {
        let mut handles = Vec::new();
        for batch in batches {
            let progress = progress.clone();
            handles.push(scope.spawn(move || -> Result<Vec<Outcome>, String> {
                let device = batch.device;
                let started = Instant::now();
                if let Some(report) = &progress {
                    (report)(DeviceProgress {
                        device,
                        walks: batch.entries.len(),
                        done: false,
                        elapsed_ms: 0,
                    });
                }
                let mut gpu =
                    Gpu::open(device).map_err(|error| format!("gpu {device}: {error}"))?;
                let mut jobs = Vec::with_capacity(batch.entries.len());
                for entry in &batch.entries {
                    jobs.push(
                        Job::new(
                            &entry.job.ann,
                            entry.job.seeds.clone(),
                            entry.job.shift_limit,
                            entry.job.parent_shift,
                            entry.job.l,
                            entry.job.k,
                            entry.job.mode,
                        )
                        .map_err(|error| format!("gpu {device}: {error}"))?,
                    );
                }
                let outs = gpu
                    .run(
                        &batch.targets,
                        batch.control,
                        batch.output,
                        batch.advance_threshold,
                        &jobs,
                    )
                    .map_err(|error| format!("gpu {device}: {error}"))?;
                if outs.len() != batch.entries.len() {
                    return Err(format!(
                        "gpu {device}: short result batch {} != {}",
                        outs.len(),
                        batch.entries.len()
                    ));
                }
                if let Some(report) = &progress {
                    (report)(DeviceProgress {
                        device,
                        walks: batch.entries.len(),
                        done: true,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                }
                Ok(batch
                    .entries
                    .into_iter()
                    .zip(outs)
                    .map(|(entry, out)| Outcome {
                        device,
                        offset: entry.offset,
                        nonce: entry.nonce,
                        error: out.error,
                        shift: out.shift,
                        valid: out.valid,
                        ticks: u64::from(out.ticks),
                        ann: out.ann,
                    })
                    .collect())
            }));
        }
        let mut outcomes = Vec::new();
        for handle in handles {
            let batch = handle
                .join()
                .map_err(|_| "GPU worker panicked".to_string())??;
            outcomes.extend(batch);
        }
        Ok(outcomes)
    })?;
    Ok(outcomes)
}

#[cfg(not(feature = "cuda"))]
pub fn execute(
    _batches: Vec<Batch>,
    _progress: Option<Arc<dyn Fn(DeviceProgress) + Send + Sync>>,
) -> Result<Vec<Outcome>, String> {
    Err("this binary was built without the `cuda` feature".to_string())
}
