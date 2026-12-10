//! Mining feed and snapshot projection.
//!
//! The supervisor publishes immutable snapshots over a bounded standard
//! channel. The UI drains whatever has arrived on its timer and converts the
//! latest one into [`UiState`]; nothing here blocks the UI thread.

use std::sync::mpsc::{Receiver, Sender};

use mining::{
    AnnState as MiningAnnState, ArtifactState as MiningArtifactState, ConnectionState,
    MiningCommand, MiningHandle, MiningRunState, MiningSnapshot, ScorerState as MiningScorerState,
    device_label,
};

use crate::UiConfig;
use crate::pages::{
    AnnInfo, AnnNodeInfo, AnnState, AnnTreeInfo, ArtifactInfo, ArtifactState, BestInfo,
    ConnectionKind, CreditInfo, DeviceInfo, EpochInfo, ErrorInfo, HashrateInfo, JobInfo, LogInfo,
    LogKind, RunState, ScorerInfo, ScorerState, SharesInfo, UiState, VerdictRow, WorkerInfo,
};

/// The UI's handle to the mining supervisor.
pub(crate) struct MiningFeed {
    snapshots: Option<Receiver<MiningSnapshot>>,
    commands: Option<Sender<MiningCommand>>,
}

impl MiningFeed {
    pub fn new(handle: MiningHandle) -> Self {
        Self {
            snapshots: Some(handle.snapshots),
            commands: Some(handle.commands),
        }
    }

    /// A feed with no supervisor attached, used by constructor tests.
    #[cfg(test)]
    pub fn disconnected() -> Self {
        Self {
            snapshots: None,
            commands: None,
        }
    }

    /// The newest snapshot received since the last drain, if any.
    pub fn drain(&mut self) -> Option<MiningSnapshot> {
        let receiver = self.snapshots.as_ref()?;
        let mut latest = None;
        while let Ok(snapshot) = receiver.try_recv() {
            latest = Some(snapshot);
        }
        latest
    }

    /// Commands accepted by the supervisor, for views that render controls.
    pub fn commands(&self) -> Option<&Sender<MiningCommand>> {
        self.commands.as_ref()
    }

    /// Sends a command, ignoring a closed channel: the missing snapshot is the
    /// report.
    pub fn send(&self, command: MiningCommand) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
}

impl UiState {
    /// The shell's state before the first snapshot arrives.
    pub fn initial(config: &UiConfig) -> Self {
        Self {
            rig_configured: config.rig_masked.is_some(),
            rig_masked: config.rig_masked.clone(),
            rig_source: if config.rig_source.is_empty() {
                "none".to_owned()
            } else {
                config.rig_source.clone()
            },
            rig_storage: config.rig_storage.clone(),
            device: "—".to_owned(),
            ..Self::default()
        }
    }

    /// Projects a display-only state from a mining snapshot and the static
    /// config provenance. Large ANN trees stay behind one clone.
    pub fn from_snapshot(snapshot: &MiningSnapshot, config: &UiConfig) -> Self {
        Self {
            connection: connection_kind(snapshot.connection),
            rig_configured: snapshot.rig_configured,
            rig_masked: if snapshot.rig_configured {
                Some(snapshot.rig_label.clone())
            } else {
                config.rig_masked.clone()
            },
            rig_source: if config.rig_source.is_empty() {
                "none".to_owned()
            } else {
                config.rig_source.clone()
            },
            rig_storage: config.rig_storage.clone(),
            endpoint: (!snapshot.endpoint.is_empty()).then(|| snapshot.endpoint.clone()),
            accounting_mode: snapshot.accounting_mode.clone(),
            device: device_label(snapshot.device).to_owned(),
            session_id: snapshot.session_id.clone(),
            capabilities: snapshot.capabilities.clone(),
            server_offset_ms: snapshot.server_offset_ms.map(|offset| offset as f64),
            rtt_ms: snapshot.rtt_ms,
            reconnecting: snapshot.reconnecting,
            paused: snapshot.paused,
            connected_since: snapshot.connected_since,
            hashrate: snapshot.hashrate.as_ref().map(|hashrate| HashrateInfo {
                hashes_per_second: hashrate.hashes_per_second.clone(),
                window_ms: hashrate.window_ms,
                devices: hashrate
                    .devices
                    .iter()
                    .map(|device| DeviceInfo {
                        id: device.id.clone(),
                        hashes_per_second: device.hashes_per_second.clone(),
                        kind: device.kind.clone(),
                        model: device.model.clone(),
                        utilization_percent: device.utilization_percent,
                        temperature_c: device.temperature_c,
                        power_w: device.power_w,
                        fan_percent: device.fan_percent,
                        fan_rpm: device.fan_rpm,
                        core_clock_mhz: device.core_clock_mhz,
                        memory_clock_mhz: device.memory_clock_mhz,
                        memory_used_mb: device.memory_used_mb,
                        memory_total_mb: device.memory_total_mb,
                        threads: device.threads,
                    })
                    .collect(),
            }),
            epoch: snapshot.epoch.as_ref().map(epoch_info),
            job: snapshot.job.as_ref().map(job_info),
            artifact: ArtifactInfo {
                state: artifact_state(snapshot.artifact.state),
                from_cache: snapshot.artifact.from_cache,
                targets: snapshot.artifact.targets_length,
                shift_limit: snapshot.artifact.shift_limit,
                public_key_available: snapshot.artifact.public_key_available,
                error: snapshot
                    .artifact
                    .error
                    .as_ref()
                    .map(|error| error.message.clone()),
            },
            scorer: ScorerInfo {
                state: scorer_state(snapshot.scorer.state),
                version: snapshot.scorer.version.clone(),
                backend: snapshot.scorer.backend.clone(),
                device: device_label(snapshot.scorer.device).to_owned(),
                abi: snapshot.scorer.abi_version,
                path: snapshot.scorer.library_path.clone(),
                error: snapshot
                    .scorer
                    .error
                    .as_ref()
                    .map(|error| error.message.clone()),
            },
            worker: WorkerInfo {
                state: run_state(snapshot.worker.state),
                attempts: snapshot.worker.attempts,
                elapsed_ms: snapshot.worker.elapsed_ms,
                attempts_per_second: snapshot.worker.attempts_per_second,
                candidates: snapshot.worker.candidates,
                best: snapshot.worker.best.as_ref().map(|best| BestInfo {
                    score: best.score,
                    shift: best.shift,
                    nonce: best.nonce.clone(),
                    parent_error: best.parent_error,
                }),
                stop_reason: snapshot.worker.stop_reason.clone(),
            },
            shares: SharesInfo {
                submitted: snapshot.shares.submitted,
                inflight: snapshot.shares.inflight,
                queued: snapshot.shares.queued,
                accepted: snapshot.shares.accepted,
                rejected: snapshot.shares.rejected,
                stale: snapshot.shares.stale,
                duplicates: snapshot.shares.duplicates,
                dropped: snapshot.shares.dropped,
                provider_pending: snapshot.shares.provider_pending,
                queue_full: snapshot.shares.queue_full,
                verdicts: snapshot.shares.verdicts.iter().map(verdict_row).collect(),
            },
            credit: snapshot.credit.as_ref().map(|credit| CreditInfo {
                epoch: credit.epoch,
                accepted_shares: credit.accepted_shares,
                credited_score: credit.credited_score.clone(),
                pending_score: credit.pending_score.clone(),
                unit: "score".to_owned(),
            }),
            ann: AnnInfo {
                state: ann_state(snapshot.ann.state),
                ann_bytes: snapshot.ann.ann_bytes,
                root_score: snapshot.ann.root.as_ref().map(|root| root.score.clone()),
                root_shift: snapshot.ann.root.as_ref().and_then(|root| root.shift),
                root_id: snapshot.ann.root.as_ref().map(|root| root.id.clone()),
                preview: snapshot.ann.preview.clone(),
                tree: snapshot.ann.tree.as_ref().map(|tree| AnnTreeInfo {
                    nodes: tree
                        .nodes
                        .iter()
                        .map(|node| AnnNodeInfo {
                            id: node.id.clone(),
                            parent_id: node.parent_id.clone(),
                            depth: u16::from(node.depth),
                            score: node.score.clone(),
                            shift: node.shift,
                            ranking_key: node.ranking_key,
                            state: node.state.clone(),
                            child_count: node.child_count,
                            source: node.source.clone(),
                        })
                        .collect(),
                    current_id: tree.current_id.clone(),
                    visited: tree.visited,
                    total: tree.total,
                    partial: tree.partial.unwrap_or(false),
                }),
            },
            errors: snapshot
                .errors
                .iter()
                .map(|error| ErrorInfo {
                    at: error.at,
                    code: error.code.clone(),
                    message: error.message.clone(),
                })
                .collect(),
            updated_at: snapshot.updated_at,
            logs: snapshot
                .logs
                .iter()
                .map(|entry| LogInfo {
                    at: entry.at,
                    kind: match entry.level {
                        mining::LogLevel::Info => LogKind::Info,
                        mining::LogLevel::Warn => LogKind::Warn,
                        mining::LogLevel::Error => LogKind::Error,
                    },
                    message: entry.message.clone(),
                })
                .collect(),
        }
    }
}

fn connection_kind(state: ConnectionState) -> ConnectionKind {
    match state {
        ConnectionState::Connecting => ConnectionKind::Connecting,
        ConnectionState::Handshaking => ConnectionKind::Handshaking,
        ConnectionState::Ready => ConnectionKind::Ready,
        ConnectionState::Unassigned => ConnectionKind::Unassigned,
        ConnectionState::Degraded => ConnectionKind::Degraded,
        ConnectionState::Closed => ConnectionKind::Closed,
    }
}

fn artifact_state(state: MiningArtifactState) -> ArtifactState {
    match state {
        MiningArtifactState::None => ArtifactState::None,
        MiningArtifactState::Fetching => ArtifactState::Fetching,
        MiningArtifactState::Verified => ArtifactState::Verified,
        MiningArtifactState::Error => ArtifactState::Error,
    }
}

fn scorer_state(state: MiningScorerState) -> ScorerState {
    match state {
        MiningScorerState::Idle => ScorerState::Idle,
        MiningScorerState::Loading => ScorerState::Loading,
        MiningScorerState::Ready => ScorerState::Ready,
        MiningScorerState::Unavailable => ScorerState::Unavailable,
    }
}

fn run_state(state: MiningRunState) -> RunState {
    match state {
        MiningRunState::Idle => RunState::Idle,
        MiningRunState::Starting => RunState::Starting,
        MiningRunState::Running => RunState::Running,
        MiningRunState::Stopped => RunState::Stopped,
        MiningRunState::Error => RunState::Error,
    }
}

fn ann_state(state: MiningAnnState) -> AnnState {
    match state {
        MiningAnnState::None => AnnState::None,
        MiningAnnState::Ready => AnnState::Ready,
    }
}

fn epoch_info(epoch: &mining::EpochView) -> EpochInfo {
    EpochInfo {
        epoch: epoch.epoch,
        phase: epoch.phase.clone(),
        starts_at: epoch.starts_at,
        ends_at: epoch.ends_at,
    }
}

fn job_info(job: &mining::JobView) -> JobInfo {
    JobInfo {
        job_id: job.job_id.clone(),
        algorithm_id: job.algorithm_id.clone(),
        algorithm_version: job.algorithm_version.clone(),
        epoch: job.epoch,
        issued_at: job.issued_at,
        deadline: job.deadline,
        parent_tick: job.parent_tick,
        parent_index: job.parent_index,
        parent_score: job.parent_score.clone(),
        parent_ann_bytes: job.parent_ann_bytes,
        parent_shift: job.parent_shift,
        anchor_tick: job.anchor_tick,
        artifact_url: job.artifact_url.clone(),
        artifact_size: job.artifact_size,
        pool_threshold: job.thresholds.pool.clone(),
        network_threshold: job.thresholds.network.clone(),
        nonce_min: job.nonce_range.min.clone(),
        nonce_max: job.nonce_range.max.clone(),
    }
}

fn verdict_row(verdict: &mining::VerdictView) -> VerdictRow {
    VerdictRow {
        at: verdict.at,
        share_id: verdict.share_id.clone(),
        status: verdict.status.clone(),
        stage: verdict.stage.clone(),
        final_: verdict.final_,
        reason: verdict.reason_code.clone(),
        score: verdict.score.clone(),
        credit: verdict.credit.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glyph_scorer::Device;

    fn config() -> UiConfig {
        UiConfig {
            rig_masked: Some("abcd…wxyz".to_owned()),
            rig_source: "file".to_owned(),
            config_path: std::path::PathBuf::from("/tmp/config.toml"),
            ..UiConfig::default()
        }
    }

    #[test]
    fn a_snapshot_projects_without_secrets() {
        let snapshot = MiningSnapshot::initial(
            true,
            "abcd…wxyz".to_owned(),
            "wss://example.test/gpp/v1".to_owned(),
            Device::Cpu,
        );
        let state = UiState::from_snapshot(&snapshot, &config());
        assert_eq!(state.connection, ConnectionKind::Connecting);
        assert!(state.rig_configured);
        assert_eq!(state.rig_masked.as_deref(), Some("abcd…wxyz"));
        assert_eq!(state.device, "cpu");
        assert_eq!(state.endpoint.as_deref(), Some("wss://example.test/gpp/v1"));
        assert!(state.pending_connection());
    }

    #[test]
    fn feed_without_a_supervisor_yields_nothing() {
        let mut feed = MiningFeed::disconnected();
        assert!(feed.drain().is_none());
        assert!(feed.commands().is_none());
    }
}
