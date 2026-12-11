//! Stateful hardware telemetry sampler.
//!
//! The sampler owns the previous `/proc/stat` and RAPL counters so it can turn
//! monotonic counters into utilization and wattage, and it bounds every
//! subprocess call so a stalled `nvidia-smi` never delays the mining loop for
//! more than [`NVIDIA_SMI_TIMEOUT`]. Unknown values stay `None`; nothing is
//! zero-filled or split across devices.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use glyph_scorer::Device;
use gpp_core::HashrateDevice;

const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_millis(1_500);
const NVIDIA_SMI_FAILURE_BACKOFF: Duration = Duration::from_secs(5);
const NVIDIA_SMI_SUCCESS_CACHE: Duration = Duration::from_secs(15);
const MAX_GPUS: usize = 15;

/// Hardware sampler shared by the hashrate tick and the display snapshot.
pub struct HardwareSampler {
    cpu: Option<CpuStatic>,
    previous_stat: Option<CpuStat>,
    previous_rapl: Option<(Instant, u64)>,
    gpus: Vec<GpuSample>,
    gpus_checked_at: Option<Instant>,
    gpus_failed_at: Option<Instant>,
}

impl HardwareSampler {
    pub fn new() -> Self {
        Self {
            cpu: read_cpu_static(),
            previous_stat: read_cpu_stat(),
            previous_rapl: read_rapl_energy().map(|energy| (Instant::now(), energy)),
            gpus: Vec::new(),
            gpus_checked_at: None,
            gpus_failed_at: None,
        }
    }

    /// Sample every device once. `total_hashes_per_second` is the measured
    /// aggregate; it lands on the CPU entry in CPU/auto mode and on `gpu0` only
    /// when exactly one GPU exists.
    pub fn devices(&mut self, mode: Device, total_hashes_per_second: &str) -> Vec<HashrateDevice> {
        let utilization = self.cpu_utilization();
        let gpus = self.gpu_samples();
        let cpu_active = !matches!(mode, Device::Gpu);
        let gpu_active = matches!(mode, Device::Gpu);
        let single_gpu = gpus.len() == 1;
        // A GPU worker owns one physical device. Without this filter every
        // worker would report all seven GPUs with a zero rate, and the pool
        // dashboard would lose the lane's real hashrate.
        let selected_gpu = selected_gpu();

        let mut devices = Vec::with_capacity(1 + gpus.len().min(MAX_GPUS));
        devices.push(HashrateDevice {
            id: "cpu".to_owned(),
            hashes_per_second: if cpu_active {
                total_hashes_per_second.to_owned()
            } else {
                "0.0".to_owned()
            },
            kind: Some("cpu".to_owned()),
            model: self.cpu.as_ref().and_then(|cpu| cpu.model.clone()),
            utilization_percent: utilization,
            temperature_c: read_cpu_temperature(),
            power_w: self.cpu_power_w(),
            fan_percent: None,
            fan_rpm: None,
            core_clock_mhz: read_cpu_frequency_mhz(),
            memory_clock_mhz: None,
            memory_used_mb: None,
            memory_total_mb: None,
            threads: self.cpu.as_ref().and_then(|cpu| cpu.threads),
        });

        for gpu in gpus.into_iter().take(MAX_GPUS) {
            let owns_device = selected_gpu.is_none_or(|index| index == gpu.index);
            if gpu_active && selected_gpu.is_some() && !owns_device {
                continue;
            }
            let measured = gpu_active && (single_gpu || (selected_gpu.is_some() && owns_device));
            devices.push(HashrateDevice {
                id: format!("gpu{}", gpu.index),
                hashes_per_second: if measured {
                    total_hashes_per_second.to_owned()
                } else {
                    "0.0".to_owned()
                },
                kind: Some("gpu".to_owned()),
                model: gpu.model,
                utilization_percent: gpu.utilization_percent,
                temperature_c: gpu.temperature_c,
                power_w: gpu.power_w,
                fan_percent: gpu.fan_percent,
                fan_rpm: None,
                core_clock_mhz: gpu.core_clock_mhz,
                memory_clock_mhz: gpu.memory_clock_mhz,
                memory_used_mb: gpu.memory_used_mb,
                memory_total_mb: gpu.memory_total_mb,
                threads: None,
            });
        }

        devices
    }

    fn cpu_utilization(&mut self) -> Option<f64> {
        let current = read_cpu_stat()?;
        let utilization = self
            .previous_stat
            .and_then(|previous| cpu_utilization(previous, current));
        self.previous_stat = Some(current);
        utilization
    }

    fn cpu_power_w(&mut self) -> Option<f64> {
        let energy = read_rapl_energy()?;
        let now = Instant::now();
        let power = self.previous_rapl.and_then(|(at, previous)| {
            let elapsed = now.duration_since(at).as_secs_f64();
            if elapsed < 0.1 || energy < previous {
                return None;
            }
            let watts = (energy - previous) as f64 / elapsed / 1_000_000.0;
            (watts.is_finite() && (0.0..=100_000.0).contains(&watts)).then_some(watts)
        });
        self.previous_rapl = Some((now, energy));
        power
    }

    fn gpu_samples(&mut self) -> Vec<GpuSample> {
        let now = Instant::now();
        if self
            .gpus_failed_at
            .is_some_and(|at| now.duration_since(at) < NVIDIA_SMI_FAILURE_BACKOFF)
        {
            return self.gpus.clone();
        }
        if self
            .gpus_checked_at
            .is_some_and(|at| now.duration_since(at) < NVIDIA_SMI_SUCCESS_CACHE)
        {
            return self.gpus.clone();
        }
        match query_nvidia_smi() {
            Ok(gpus) => {
                self.gpus = gpus;
                self.gpus_checked_at = Some(now);
                self.gpus_failed_at = None;
            }
            Err(()) => {
                // A missing or hung nvidia-smi means we cannot observe the
                // GPUs now; do not report stale per-device numbers.
                self.gpus.clear();
                self.gpus_failed_at = Some(now);
                self.gpus_checked_at = None;
            }
        }
        self.gpus.clone()
    }
}

impl Default for HardwareSampler {
    fn default() -> Self {
        Self::new()
    }
}

/// Physical GPU index pinned into this process by `claim_gpu`.
fn selected_gpu() -> Option<u32> {
    std::env::var("CUDA_VISIBLE_DEVICES")
        .ok()?
        .split(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

#[derive(Clone, Debug)]
struct CpuStatic {
    model: Option<String>,
    threads: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuStat {
    total: u64,
    idle: u64,
}

#[derive(Clone, Debug)]
struct GpuSample {
    index: u32,
    model: Option<String>,
    utilization_percent: Option<f64>,
    temperature_c: Option<f64>,
    power_w: Option<f64>,
    fan_percent: Option<f64>,
    core_clock_mhz: Option<u32>,
    memory_clock_mhz: Option<u32>,
    memory_used_mb: Option<u32>,
    memory_total_mb: Option<u32>,
}

#[cfg(target_os = "linux")]
fn read_cpu_static() -> Option<CpuStatic> {
    let text = fs::read_to_string("/proc/cpuinfo").ok()?;
    let (model, threads, _) = parse_cpuinfo(&text);
    (model.is_some() || threads.is_some()).then_some(CpuStatic { model, threads })
}

#[cfg(not(target_os = "linux"))]
fn read_cpu_static() -> Option<CpuStatic> {
    let model = std::env::var("PROCESSOR_IDENTIFIER")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value.len() <= 128);
    let threads = std::thread::available_parallelism()
        .ok()
        .map(|count| count.get().min(u32::MAX as usize) as u32);
    (model.is_some() || threads.is_some()).then_some(CpuStatic { model, threads })
}

fn parse_cpuinfo(text: &str) -> (Option<String>, Option<u32>, Option<u32>) {
    let mut model = None;
    let mut threads = 0u32;
    let mut frequency = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "processor" {
            threads = threads.saturating_add(1);
        } else if key == "model name" && model.is_none() {
            if !value.is_empty() && value.len() <= 128 {
                model = Some(value.to_owned());
            }
        } else if key == "cpu MHz" && frequency.is_none() {
            frequency = value
                .parse::<f64>()
                .ok()
                .filter(|mhz| mhz.is_finite() && *mhz >= 0.0)
                .map(|mhz| mhz.round() as u32);
        }
    }
    (model, (threads > 0).then_some(threads), frequency)
}

#[cfg(target_os = "linux")]
fn read_cpu_frequency_mhz() -> Option<u32> {
    let text = fs::read_to_string("/proc/cpuinfo").ok()?;
    parse_cpuinfo(&text).2
}

#[cfg(not(target_os = "linux"))]
fn read_cpu_frequency_mhz() -> Option<u32> {
    None
}

#[cfg(target_os = "linux")]
fn read_cpu_stat() -> Option<CpuStat> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    parse_proc_stat(&text)
}

#[cfg(not(target_os = "linux"))]
fn read_cpu_stat() -> Option<CpuStat> {
    None
}

/// Parses the aggregate `cpu` line: user, nice, system, idle, iowait, irq,
/// softirq, steal, guest, guest_nice.
fn parse_proc_stat(text: &str) -> Option<CpuStat> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if fields.len() < 5 {
        return None;
    }
    let idle = fields[3].saturating_add(fields[4]);
    let total = fields.iter().copied().sum();
    Some(CpuStat { total, idle })
}

fn cpu_utilization(previous: CpuStat, current: CpuStat) -> Option<f64> {
    let total = current.total.checked_sub(previous.total)?;
    let idle = current.idle.checked_sub(previous.idle)?;
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle) as f64 / total as f64 * 100.0;
    Some(busy.clamp(0.0, 100.0))
}

#[cfg(target_os = "linux")]
fn read_rapl_energy() -> Option<u64> {
    for index in 0..4 {
        let path = format!("/sys/class/powercap/intel-rapl:{index}/energy_uj");
        if let Some(energy) = read_u64(Path::new(&path)) {
            return Some(energy);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_rapl_energy() -> Option<u64> {
    None
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(target_os = "linux")]
fn read_cpu_temperature() -> Option<f64> {
    let mut best: Option<(u8, f64)> = None;
    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            let Ok(files) = fs::read_dir(&path) else {
                continue;
            };
            let mut inputs: Vec<_> = files
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("temp") && name.ends_with("_input"))
                })
                .collect();
            inputs.sort();
            for input in inputs {
                let Some(celsius) = read_millidegrees(&input) else {
                    continue;
                };
                let label = input.with_file_name(
                    input
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default()
                        .replace("_input", "_label"),
                );
                let label = fs::read_to_string(label).unwrap_or_default();
                let preferred = label.to_ascii_lowercase();
                let priority = if preferred.contains("package")
                    || preferred.contains("tctl")
                    || preferred.contains("tdie")
                    || preferred.contains("cpu")
                {
                    0
                } else {
                    1
                };
                if best.is_none_or(|(seen, _)| priority < seen) {
                    best = Some((priority, celsius));
                }
            }
        }
    }
    if let Some((_, celsius)) = best {
        return Some(celsius);
    }

    let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
        return None;
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with("thermal_zone") {
            continue;
        }
        let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
        let kind = kind.trim().to_ascii_lowercase();
        if !kind.contains("cpu") && !kind.contains("x86_pkg_temp") && !kind.contains("soc") {
            continue;
        }
        if let Some(celsius) = read_millidegrees(&path.join("temp")) {
            return Some(celsius);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_cpu_temperature() -> Option<f64> {
    None
}

#[cfg(target_os = "linux")]
fn read_millidegrees(path: &Path) -> Option<f64> {
    let millidegrees = read_u64(path)?;
    let celsius = millidegrees as f64 / 1000.0;
    (0.0..=200.0).contains(&celsius).then_some(celsius)
}

fn query_nvidia_smi() -> Result<Vec<GpuSample>, ()> {
    let mut child = Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,utilization.gpu,temperature.gpu,power.draw,fan.speed,clocks.sm,clocks.mem,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;

    let deadline = Instant::now() + NVIDIA_SMI_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(());
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    }

    let output = child.wait_with_output().map_err(|_| ())?;
    if !output.status.success() {
        return Err(());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_nvidia_smi_csv(&text))
}

fn parse_nvidia_smi_csv(text: &str) -> Vec<GpuSample> {
    let mut gpus: Vec<_> = text.lines().filter_map(parse_nvidia_smi_line).collect();
    gpus.sort_by_key(|gpu| gpu.index);
    gpus
}

fn parse_nvidia_smi_line(line: &str) -> Option<GpuSample> {
    let fields: Vec<&str> = line.split(',').map(str::trim).collect();
    if fields.len() < 10 {
        return None;
    }
    let index: u32 = fields[0].parse().ok()?;
    let name = fields[1..fields.len() - 8].join(", ");
    let name = name.trim();
    let tail = &fields[fields.len() - 8..];
    Some(GpuSample {
        index,
        model: (!name.is_empty() && name.len() <= 128).then(|| name.to_owned()),
        utilization_percent: metric(tail[0], Some(100.0)),
        temperature_c: metric(tail[1], Some(200.0)),
        power_w: metric(tail[2], None),
        fan_percent: metric(tail[3], Some(100.0)),
        core_clock_mhz: integer(tail[4]),
        memory_clock_mhz: integer(tail[5]),
        memory_used_mb: integer(tail[6]),
        memory_total_mb: integer(tail[7]),
    })
}

fn metric(raw: &str, maximum: Option<f64>) -> Option<f64> {
    if raw.is_empty() || raw.starts_with('[') || raw.eq_ignore_ascii_case("n/a") {
        return None;
    }
    let value: f64 = raw.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    if maximum.is_some_and(|maximum| value > maximum) {
        return None;
    }
    Some(value)
}

fn integer(raw: &str) -> Option<u32> {
    if raw.is_empty() || raw.starts_with('[') || raw.eq_ignore_ascii_case("n/a") {
        return None;
    }
    raw.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_deltas_become_utilization() {
        let first =
            parse_proc_stat("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 50 0 50 350 50 0 0 0 0 0\n")
                .unwrap();
        assert_eq!(first.idle, 800);
        assert_eq!(first.total, 1_000);

        let second = parse_proc_stat("cpu  200 0 200 800 100 0 0 0 0 0\n").unwrap();
        assert_eq!(second.total, 1_300);
        let utilization = cpu_utilization(first, second).unwrap();
        assert!((utilization - 66.666_667).abs() < 0.001);

        assert!(parse_proc_stat("intr 1 2 3\n").is_none());
        assert!(cpu_utilization(second, second).is_none());
    }

    #[test]
    fn cpuinfo_extracts_model_threads_and_frequency() {
        let text = "processor\t: 0\nmodel name\t: AMD Ryzen 9 7950X\ncpu MHz\t\t: 5200.000\n\n\
                    processor\t: 1\nmodel name\t: AMD Ryzen 9 7950X\ncpu MHz\t\t: 5100.000\n";
        let (model, threads, frequency) = parse_cpuinfo(text);
        assert_eq!(model.as_deref(), Some("AMD Ryzen 9 7950X"));
        assert_eq!(threads, Some(2));
        assert_eq!(frequency, Some(5_200));
    }

    #[test]
    fn nvidia_smi_csv_parses_every_device_and_skips_unknown_values() {
        let gpus = parse_nvidia_smi_csv(
            "0, NVIDIA GeForce RTX 4090, 98, 72, 410.53, 55, 2520, 10501, 2048, 24576\n\
             1, NVIDIA GeForce RTX 3060, [Not Supported], 55, 120.10, [N/A], 1800, 7500, 512, 12288\n",
        );
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].index, 0);
        assert_eq!(gpus[0].model.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(gpus[0].utilization_percent, Some(98.0));
        assert_eq!(gpus[0].power_w, Some(410.53));
        assert_eq!(gpus[0].memory_total_mb, Some(24576));
        assert_eq!(gpus[1].utilization_percent, None);
        assert_eq!(gpus[1].fan_percent, None);
        assert_eq!(gpus[1].temperature_c, Some(55.0));
        assert_eq!(gpus[1].core_clock_mhz, Some(1800));
    }

    #[test]
    fn nvidia_smi_csv_handles_commas_in_the_model_name() {
        let gpus = parse_nvidia_smi_csv(
            "0, NVIDIA A100, PCIe, 4GB, 10, 40, 70.0, 30, 1410, 1215, 1024, 40960\n",
        );
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].model.as_deref(), Some("NVIDIA A100, PCIe, 4GB"));
        assert_eq!(gpus[0].power_w, Some(70.0));
    }

    #[test]
    fn cpu_sample_always_has_a_cpu_entry_with_available_metadata() {
        let mut sampler = HardwareSampler::new();
        let devices = sampler.devices(Device::Cpu, "0.0");
        assert_eq!(devices[0].id, "cpu");
        assert_eq!(devices[0].kind.as_deref(), Some("cpu"));
        assert_eq!(devices[0].hashes_per_second, "0.0");
        #[cfg(target_os = "linux")]
        if Path::new("/proc/cpuinfo").exists() {
            assert!(
                devices[0]
                    .model
                    .as_deref()
                    .is_some_and(|model| !model.is_empty())
            );
            assert!(devices[0].threads.is_some_and(|threads| threads > 0));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn consecutive_cpu_samples_report_utilization() {
        if !Path::new("/proc/stat").exists() {
            return;
        }
        let mut sampler = HardwareSampler::new();
        let _ = sampler.devices(Device::Cpu, "0.0");
        thread::sleep(Duration::from_millis(150));
        let devices = sampler.devices(Device::Cpu, "0.0");
        assert!(
            devices[0]
                .utilization_percent
                .is_some_and(|value| (0.0..=100.0).contains(&value))
        );
    }

    #[test]
    fn cpu_mode_places_the_measured_rate_on_the_cpu_entry() {
        let mut sampler = HardwareSampler {
            cpu: Some(CpuStatic {
                model: Some("test cpu".into()),
                threads: Some(8),
            }),
            previous_stat: None,
            previous_rapl: None,
            gpus: Vec::new(),
            gpus_checked_at: Some(Instant::now()),
            gpus_failed_at: None,
        };
        let devices = sampler.devices(Device::Cpu, "123.4");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "cpu");
        assert_eq!(devices[0].hashes_per_second, "123.4");
        assert_eq!(devices[0].threads, Some(8));
    }

    #[test]
    fn gpu_mode_never_splits_a_total_across_devices() {
        let mut sampler = HardwareSampler {
            cpu: None,
            previous_stat: None,
            previous_rapl: None,
            gpus: vec![
                GpuSample {
                    index: 0,
                    model: Some("gpu a".into()),
                    utilization_percent: None,
                    temperature_c: None,
                    power_w: None,
                    fan_percent: None,
                    core_clock_mhz: None,
                    memory_clock_mhz: None,
                    memory_used_mb: None,
                    memory_total_mb: None,
                },
                GpuSample {
                    index: 1,
                    model: Some("gpu b".into()),
                    utilization_percent: None,
                    temperature_c: None,
                    power_w: None,
                    fan_percent: None,
                    core_clock_mhz: None,
                    memory_clock_mhz: None,
                    memory_used_mb: None,
                    memory_total_mb: None,
                },
            ],
            gpus_checked_at: Some(Instant::now()),
            gpus_failed_at: None,
        };
        let devices = sampler.devices(Device::Gpu, "999.0");
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].hashes_per_second, "0.0");
        assert_eq!(devices[1].hashes_per_second, "0.0");
        assert_eq!(devices[2].hashes_per_second, "0.0");

        sampler.gpus.truncate(1);
        let devices = sampler.devices(Device::Gpu, "999.0");
        assert_eq!(devices[1].id, "gpu0");
        assert_eq!(devices[1].hashes_per_second, "999.0");
    }
}
