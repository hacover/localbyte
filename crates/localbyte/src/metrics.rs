//! Whole-workstation host CPU/RAM and NVIDIA per-GPU metrics collection and sampling.

use crate::{events::EventBus, state::unix_secs};
use nvml_wrapper::{Nvml, error::NvmlError};
use serde::{Deserialize, Serialize};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use sysinfo::System;

/// Default background metrics polling interval.
pub const DEFAULT_SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

const SAMPLER_SLEEP_CHUNK: Duration = Duration::from_millis(50);

/// Availability state for a metrics section or device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricAvailability {
    Available,
    Unavailable,
    Unsupported,
}

/// Host CPU utilization snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CpuMetrics {
    pub status: MetricAvailability,
    pub usage_percent: Option<f32>,
    pub logical_cores: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for CpuMetrics {
    fn default() -> Self {
        Self::unavailable(None)
    }
}

impl CpuMetrics {
    fn unavailable(error: Option<String>) -> Self {
        Self {
            status: MetricAvailability::Unavailable,
            usage_percent: None,
            logical_cores: None,
            error,
        }
    }
}

/// Host memory utilization snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryMetrics {
    pub status: MetricAvailability,
    pub used_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for MemoryMetrics {
    fn default() -> Self {
        Self::unavailable(None)
    }
}

impl MemoryMetrics {
    fn unavailable(error: Option<String>) -> Self {
        Self {
            status: MetricAvailability::Unavailable,
            used_bytes: None,
            total_bytes: None,
            error,
        }
    }
}

/// Per-GPU NVIDIA telemetry snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpuDeviceMetrics {
    pub uuid: String,
    pub index: u32,
    pub name: String,
    pub status: MetricAvailability,
    pub utilization_percent: Option<u32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregated NVIDIA GPU telemetry section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpuSectionMetrics {
    pub status: MetricAvailability,
    pub devices: Vec<GpuDeviceMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for GpuSectionMetrics {
    fn default() -> Self {
        Self {
            status: MetricAvailability::Unavailable,
            devices: Vec::new(),
            error: None,
        }
    }
}

/// Whole-workstation host and GPU metrics snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostMetrics {
    pub status: MetricAvailability,
    pub sampled_at: Option<u64>,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub gpus: GpuSectionMetrics,
}

impl Default for HostMetrics {
    fn default() -> Self {
        Self {
            status: MetricAvailability::Unavailable,
            sampled_at: None,
            cpu: CpuMetrics::default(),
            memory: MemoryMetrics::default(),
            gpus: GpuSectionMetrics::default(),
        }
    }
}

/// Collects host CPU and memory metrics.
pub trait HostCollector: Send {
    /// Samples host CPU and memory metrics.
    fn collect(&mut self) -> (CpuMetrics, MemoryMetrics);
}

/// Collects NVIDIA GPU metrics.
pub trait GpuCollector: Send {
    /// Samples GPU section metrics across detected devices.
    fn collect(&mut self) -> GpuSectionMetrics;
}

/// Host CPU and memory collector backed by `sysinfo`.
pub struct SysinfoCollector {
    system: Option<System>,
    init_error: Option<String>,
    cpu_warmed_up: bool,
}

impl SysinfoCollector {
    /// Creates a new `sysinfo`-backed host collector.
    pub fn new() -> Self {
        match System::new() {
            Ok(system) => Self {
                system: Some(system),
                init_error: None,
                cpu_warmed_up: false,
            },
            Err(err) => Self {
                system: None,
                init_error: Some(format!("failed to initialize sysinfo: {err}")),
                cpu_warmed_up: false,
            },
        }
    }

    fn collect_memory(system: &mut System) -> MemoryMetrics {
        system.refresh_memory();
        let total = system.total_memory();
        if total == 0 {
            return MemoryMetrics::unavailable(Some("host memory metrics unavailable".to_string()));
        }
        MemoryMetrics {
            status: MetricAvailability::Available,
            used_bytes: Some(system.used_memory()),
            total_bytes: Some(total),
            error: None,
        }
    }

    fn collect_cpu(&mut self) -> CpuMetrics {
        let Some(system) = self.system.as_mut() else {
            return CpuMetrics::unavailable(self.init_error.clone());
        };
        system.refresh_cpu_usage();
        let cores = system.cpus().len();
        let non_zero_cores = (cores > 0).then_some(cores);

        if !self.cpu_warmed_up {
            self.cpu_warmed_up = true;
            return CpuMetrics {
                status: MetricAvailability::Unavailable,
                usage_percent: None,
                logical_cores: non_zero_cores,
                error: Some("warming up initial CPU sample".to_string()),
            };
        }

        let raw_usage = system.global_cpu_usage();
        if !raw_usage.is_finite() || cores == 0 {
            return CpuMetrics {
                status: MetricAvailability::Unavailable,
                usage_percent: None,
                logical_cores: non_zero_cores,
                error: Some("host CPU metrics unavailable".to_string()),
            };
        }

        let clamped = raw_usage.clamp(0.0, 100.0);
        let rounded = (clamped * 10.0).round() / 10.0;
        CpuMetrics {
            status: MetricAvailability::Available,
            usage_percent: Some(rounded),
            logical_cores: Some(cores),
            error: None,
        }
    }
}

impl Default for SysinfoCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl HostCollector for SysinfoCollector {
    fn collect(&mut self) -> (CpuMetrics, MemoryMetrics) {
        let memory = match self.system.as_mut() {
            Some(system) => Self::collect_memory(system),
            None => MemoryMetrics::unavailable(self.init_error.clone()),
        };
        let cpu = self.collect_cpu();
        (cpu, memory)
    }
}

/// NVIDIA GPU metrics collector backed by NVML.
pub struct NvmlCollector {
    nvml: Option<Nvml>,
    initialize: fn() -> Result<Nvml, NvmlError>,
}

impl Default for NvmlCollector {
    fn default() -> Self {
        Self {
            nvml: None,
            initialize: Nvml::init,
        }
    }
}

impl NvmlCollector {
    /// Creates a new lazily initialized NVML collector.
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_nvml(&mut self) -> Result<&Nvml, GpuSectionMetrics> {
        if self.nvml.is_none() {
            match (self.initialize)() {
                Ok(nvml) => self.nvml = Some(nvml),
                Err(err) => {
                    let status = classify_nvml_init_error(&err);
                    return Err(GpuSectionMetrics {
                        status,
                        devices: Vec::new(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }
        Ok(self.nvml.as_ref().expect("nvml initialized above"))
    }

    fn collect_device(nvml: &Nvml, index: u32) -> GpuDeviceMetrics {
        let device = match nvml.device_by_index(index) {
            Ok(device) => device,
            Err(err) => {
                return unavailable_gpu_device(
                    index,
                    format!("unknown-gpu-{index}"),
                    format!("NVIDIA GPU {index}"),
                    format!("device handle unavailable: {err}"),
                );
            }
        };

        let name_result = device.name().map_err(|err| err.to_string());
        let uuid = match device.uuid() {
            Ok(uuid) => uuid,
            Err(err) => {
                let fallback_name = name_result.unwrap_or_else(|_| format!("NVIDIA GPU {index}"));
                return unavailable_gpu_device(
                    index,
                    format!("unknown-gpu-{index}"),
                    fallback_name,
                    format!("uuid query failed: {err}"),
                );
            }
        };

        let utilization = device
            .utilization_rates()
            .map(|u| u.gpu)
            .map_err(|err| err.to_string());
        let memory = device
            .memory_info()
            .map(|m| (m.used, m.total))
            .map_err(|err| err.to_string());

        build_gpu_device_metrics(index, uuid, name_result, utilization, memory)
    }
}

impl GpuCollector for NvmlCollector {
    fn collect(&mut self) -> GpuSectionMetrics {
        let count = {
            let nvml = match self.ensure_nvml() {
                Ok(nvml) => nvml,
                Err(section) => return section,
            };
            match nvml.device_count() {
                Ok(count) => count,
                Err(err) => {
                    // Drop handle so subsequent polls can re-initialize after a driver reset.
                    self.nvml = None;
                    return GpuSectionMetrics {
                        status: MetricAvailability::Unavailable,
                        devices: Vec::new(),
                        error: Some(err.to_string()),
                    };
                }
            }
        };

        let nvml = self
            .nvml
            .as_ref()
            .expect("nvml remains initialized when device_count succeeds");
        let devices = (0..count)
            .map(|index| Self::collect_device(nvml, index))
            .collect();
        finalize_gpu_section(devices)
    }
}

fn classify_nvml_init_error(err: &NvmlError) -> MetricAvailability {
    match err {
        NvmlError::LibloadingError(_)
        | NvmlError::DriverNotLoaded
        | NvmlError::LibraryNotFound
        | NvmlError::FailedToLoadSymbol(_) => MetricAvailability::Unsupported,
        _ => MetricAvailability::Unavailable,
    }
}

fn unavailable_gpu_device(
    index: u32,
    uuid: String,
    name: String,
    error: String,
) -> GpuDeviceMetrics {
    GpuDeviceMetrics {
        uuid,
        index,
        name,
        status: MetricAvailability::Unavailable,
        utilization_percent: None,
        vram_used_bytes: None,
        vram_total_bytes: None,
        error: Some(error),
    }
}

fn build_gpu_device_metrics(
    index: u32,
    uuid: String,
    name_result: Result<String, String>,
    utilization_result: Result<u32, String>,
    memory_result: Result<(u64, u64), String>,
) -> GpuDeviceMetrics {
    let mut errors = Vec::new();

    let name = match name_result {
        Ok(name) => name,
        Err(err) => {
            errors.push(format!("name unavailable: {err}"));
            format!("NVIDIA GPU {index}")
        }
    };

    let utilization_percent = match utilization_result {
        Ok(util) => Some(util),
        Err(err) => {
            errors.push(format!("utilization unavailable: {err}"));
            None
        }
    };

    let (vram_used_bytes, vram_total_bytes) = match memory_result {
        Ok((used, total)) => (Some(used), Some(total)),
        Err(err) => {
            errors.push(format!("memory unavailable: {err}"));
            (None, None)
        }
    };

    let status = if utilization_percent.is_some() || vram_total_bytes.is_some() {
        MetricAvailability::Available
    } else {
        MetricAvailability::Unavailable
    };

    let error = (!errors.is_empty()).then(|| errors.join("; "));

    GpuDeviceMetrics {
        uuid,
        index,
        name,
        status,
        utilization_percent,
        vram_used_bytes,
        vram_total_bytes,
        error,
    }
}

fn finalize_gpu_section(mut devices: Vec<GpuDeviceMetrics>) -> GpuSectionMetrics {
    devices.sort_by(|a, b| a.index.cmp(&b.index).then_with(|| a.uuid.cmp(&b.uuid)));

    if devices.is_empty() {
        return GpuSectionMetrics {
            status: MetricAvailability::Unsupported,
            devices,
            error: Some("no NVIDIA GPUs detected".to_string()),
        };
    }

    if devices
        .iter()
        .any(|device| device.status == MetricAvailability::Available)
    {
        GpuSectionMetrics {
            status: MetricAvailability::Available,
            devices,
            error: None,
        }
    } else {
        GpuSectionMetrics {
            status: MetricAvailability::Unavailable,
            devices,
            error: Some("NVIDIA GPU metrics unavailable".to_string()),
        }
    }
}

/// Thread-safe in-memory store for the latest host and GPU metrics snapshot.
pub struct MetricsStore(Mutex<HostMetrics>);

impl MetricsStore {
    /// Creates a new shared metrics store initialized to explicit `Unavailable` defaults.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Returns a clone of the most recently stored metrics snapshot.
    pub fn current(&self) -> HostMetrics {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replaces the stored metrics snapshot.
    pub fn update(&self, metrics: HostMetrics) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = metrics;
    }
}

impl Default for MetricsStore {
    fn default() -> Self {
        Self(Mutex::new(HostMetrics::default()))
    }
}

/// Runs one synchronous collection pass across host and GPU collectors.
pub fn collect_once(host: &mut dyn HostCollector, gpu: &mut dyn GpuCollector) -> HostMetrics {
    let (cpu, memory) = host.collect();
    let gpus = gpu.collect();
    let status = if cpu.status == MetricAvailability::Available
        || memory.status == MetricAvailability::Available
        || gpus.status == MetricAvailability::Available
    {
        MetricAvailability::Available
    } else {
        MetricAvailability::Unavailable
    };

    HostMetrics {
        status,
        sampled_at: Some(unix_secs()),
        cpu,
        memory,
        gpus,
    }
}

/// Background OS-thread metrics sampler with bounded best-effort shutdown on drop.
pub struct MetricsSampler {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MetricsSampler {
    /// Spawns the named background metrics sampler thread and performs an immediate first sample.
    pub fn spawn(
        store: Arc<MetricsStore>,
        events: Arc<EventBus>,
        node_id: String,
        interval: Duration,
        mut host: Box<dyn HostCollector>,
        mut gpu: Box<dyn GpuCollector>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("localbyte-metrics".to_string())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    sample_and_publish(&store, &events, &node_id, host.as_mut(), gpu.as_mut());
                    sleep_interruptible(&stop_flag, interval);
                }
            })
            .expect("failed to spawn localbyte-metrics sampler thread");

        Self {
            stop,
            thread: Some(handle),
        }
    }
}

impl Drop for MetricsSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            // NVML is foreign code and may stall. Detach after a bounded wait;
            // the daemon's process exit terminates the collector, never inference.
            let deadline = Instant::now() + Duration::from_millis(250);
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

fn sample_and_publish(
    store: &MetricsStore,
    events: &EventBus,
    node_id: &str,
    host: &mut dyn HostCollector,
    gpu: &mut dyn GpuCollector,
) {
    match catch_unwind(AssertUnwindSafe(|| collect_once(host, gpu))) {
        Ok(metrics) => {
            store.update(metrics);
            events.publish("metrics_changed", node_id, None, None);
        }
        Err(payload) => {
            let reason = format!("metrics collector panicked: {}", panic_message(&payload));
            store.update(HostMetrics {
                status: MetricAvailability::Unavailable,
                sampled_at: Some(unix_secs()),
                cpu: CpuMetrics::unavailable(Some(reason.clone())),
                memory: MemoryMetrics::unavailable(Some(reason.clone())),
                gpus: GpuSectionMetrics {
                    status: MetricAvailability::Unavailable,
                    devices: Vec::new(),
                    error: Some(reason),
                },
            });
        }
    }
}

fn sleep_interruptible(stop: &AtomicBool, interval: Duration) {
    let deadline = Instant::now() + interval;
    while !stop.load(Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(SAMPLER_SLEEP_CHUNK));
    }
}

fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> &str {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        msg
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.as_str()
    } else {
        "unknown panic"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StaticHostCollector {
        cpu: CpuMetrics,
        memory: MemoryMetrics,
    }

    impl HostCollector for StaticHostCollector {
        fn collect(&mut self) -> (CpuMetrics, MemoryMetrics) {
            (self.cpu.clone(), self.memory.clone())
        }
    }

    struct StubGpuCollector {
        section: GpuSectionMetrics,
    }

    impl GpuCollector for StubGpuCollector {
        fn collect(&mut self) -> GpuSectionMetrics {
            self.section.clone()
        }
    }

    struct PanickingHostCollector;

    impl HostCollector for PanickingHostCollector {
        fn collect(&mut self) -> (CpuMetrics, MemoryMetrics) {
            panic!("boom during host collection");
        }
    }

    #[test]
    fn stalled_collector_cannot_hold_shutdown_open() {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (done, finished) = std::sync::mpsc::channel();
        let sampler = MetricsSampler {
            stop: Arc::new(AtomicBool::new(false)),
            thread: Some(thread::spawn(move || {
                let _ = wait.recv();
                let _ = done.send(());
            })),
        };
        let began = Instant::now();
        drop(sampler);
        assert!(began.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn default_metrics_are_unavailable_not_zero() {
        let metrics = HostMetrics::default();
        assert_eq!(metrics.status, MetricAvailability::Unavailable);
        assert_eq!(metrics.sampled_at, None);
        assert_eq!(metrics.cpu.status, MetricAvailability::Unavailable);
        assert_eq!(metrics.cpu.usage_percent, None);
        assert_eq!(metrics.cpu.logical_cores, None);
        assert_eq!(metrics.memory.status, MetricAvailability::Unavailable);
        assert_eq!(metrics.memory.used_bytes, None);
        assert_eq!(metrics.memory.total_bytes, None);
        assert_eq!(metrics.gpus.status, MetricAvailability::Unavailable);
        assert!(metrics.gpus.devices.is_empty());

        let json = serde_json::to_value(&metrics).expect("serialize default metrics");
        assert_eq!(json["status"], "unavailable");
        assert!(json["sampled_at"].is_null());
        assert!(json["cpu"]["usage_percent"].is_null());
        assert!(json["memory"]["used_bytes"].is_null());
        assert!(json["memory"]["total_bytes"].is_null());
    }

    #[test]
    fn cpu_warmup_reports_unavailable_before_second_sample() {
        let mut collector = SysinfoCollector::new();

        let (first_cpu, first_memory) = collector.collect();
        assert_eq!(first_cpu.status, MetricAvailability::Unavailable);
        assert_eq!(first_cpu.usage_percent, None);
        assert!(first_cpu.logical_cores.is_some_and(|c| c > 0));
        assert!(
            first_cpu
                .error
                .as_deref()
                .is_some_and(|msg| msg.contains("warming up"))
        );
        assert_eq!(first_memory.status, MetricAvailability::Available);
        assert!(first_memory.total_bytes.is_some_and(|t| t > 0));

        thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);

        let (second_cpu, second_memory) = collector.collect();
        assert_eq!(second_cpu.status, MetricAvailability::Available);
        assert!(
            second_cpu
                .usage_percent
                .is_some_and(|u| (0.0..=100.0).contains(&u))
        );
        assert!(second_cpu.logical_cores.is_some_and(|c| c > 0));
        assert_eq!(second_cpu.error, None);
        assert_eq!(second_memory.status, MetricAvailability::Available);
    }

    #[test]
    fn missing_nvml_reports_unsupported_while_host_metrics_stay_available() {
        let missing_gpu = || NvmlCollector {
            nvml: None,
            initialize: || Err(NvmlError::LibraryNotFound),
        };
        let mut gpu = missing_gpu();
        let gpu_section = gpu.collect();
        assert_eq!(gpu_section.status, MetricAvailability::Unsupported);
        assert!(gpu_section.devices.is_empty());
        assert!(gpu_section.error.is_some());

        let mut host = StaticHostCollector {
            cpu: CpuMetrics {
                status: MetricAvailability::Available,
                usage_percent: Some(12.5),
                logical_cores: Some(8),
                error: None,
            },
            memory: MemoryMetrics {
                status: MetricAvailability::Available,
                used_bytes: Some(1024),
                total_bytes: Some(4096),
                error: None,
            },
        };
        let mut gpu = missing_gpu();
        let snapshot = collect_once(&mut host, &mut gpu);

        assert_eq!(snapshot.status, MetricAvailability::Available);
        assert!(snapshot.sampled_at.is_some());
        assert_eq!(snapshot.cpu.status, MetricAvailability::Available);
        assert_eq!(snapshot.memory.status, MetricAvailability::Available);
        assert_eq!(snapshot.gpus.status, MetricAvailability::Unsupported);
        assert!(snapshot.gpus.devices.is_empty());
    }

    #[test]
    fn gpu_uuids_sorted_and_partial_device_failure_never_reports_zero() {
        let dev_1_b = build_gpu_device_metrics(
            1,
            "GPU-bbb".to_string(),
            Ok("NVIDIA RTX 4090".to_string()),
            Err("NVML_ERROR_NOT_SUPPORTED".to_string()),
            Ok((2_000_000, 24_000_000)),
        );
        assert_eq!(dev_1_b.status, MetricAvailability::Available);
        assert_eq!(dev_1_b.utilization_percent, None);
        assert_eq!(dev_1_b.vram_used_bytes, Some(2_000_000));
        assert_eq!(dev_1_b.vram_total_bytes, Some(24_000_000));
        assert!(
            dev_1_b
                .error
                .as_deref()
                .is_some_and(|e| e.contains("utilization unavailable"))
        );

        let dev_1_a = build_gpu_device_metrics(
            1,
            "GPU-aaa".to_string(),
            Err("name timeout".to_string()),
            Err("util timeout".to_string()),
            Err("mem timeout".to_string()),
        );
        assert_eq!(dev_1_a.status, MetricAvailability::Unavailable);
        assert_eq!(dev_1_a.name, "NVIDIA GPU 1");
        assert_eq!(dev_1_a.utilization_percent, None);
        assert_eq!(dev_1_a.vram_used_bytes, None);
        assert_eq!(dev_1_a.vram_total_bytes, None);

        let dev_0 = build_gpu_device_metrics(
            0,
            "GPU-000".to_string(),
            Ok("NVIDIA L40S".to_string()),
            Ok(42),
            Ok((4_000_000, 48_000_000)),
        );

        let section = finalize_gpu_section(vec![dev_1_b, dev_1_a, dev_0]);
        assert_eq!(section.status, MetricAvailability::Available);
        assert_eq!(section.error, None);
        let uuids: Vec<&str> = section.devices.iter().map(|d| d.uuid.as_str()).collect();
        assert_eq!(uuids, vec!["GPU-000", "GPU-aaa", "GPU-bbb"]);
    }

    #[tokio::test]
    async fn sampler_updates_store_emits_metrics_changed_and_stops_cleanly() {
        let store = MetricsStore::new();
        let events = EventBus::new("boot-metrics-test".to_string());
        let mut sub = events.subscribe().expect("subscribe to event bus");

        let host = Box::new(StaticHostCollector {
            cpu: CpuMetrics {
                status: MetricAvailability::Available,
                usage_percent: Some(33.3),
                logical_cores: Some(16),
                error: None,
            },
            memory: MemoryMetrics {
                status: MetricAvailability::Available,
                used_bytes: Some(2_048),
                total_bytes: Some(8_192),
                error: None,
            },
        });
        let gpu = Box::new(StubGpuCollector {
            section: GpuSectionMetrics {
                status: MetricAvailability::Unsupported,
                devices: Vec::new(),
                error: Some("no gpu".to_string()),
            },
        });

        let sampler = MetricsSampler::spawn(
            Arc::clone(&store),
            Arc::clone(&events),
            "node-1".to_string(),
            Duration::from_millis(20),
            host,
            gpu,
        );

        let event = tokio::time::timeout(Duration::from_secs(2), sub.next_event())
            .await
            .expect("timed out waiting for metrics_changed event")
            .expect("event stream ended");
        assert_eq!(event.event, "metrics_changed");
        assert_eq!(event.node_id, "node-1");

        let current = store.current();
        assert_eq!(current.status, MetricAvailability::Available);
        assert!(current.sampled_at.is_some());
        assert_eq!(current.cpu.usage_percent, Some(33.3));
        assert_eq!(current.memory.used_bytes, Some(2_048));

        drop(sampler);

        let panic_store = MetricsStore::new();
        let panic_sampler = MetricsSampler::spawn(
            Arc::clone(&panic_store),
            events,
            "node-1".to_string(),
            Duration::from_millis(20),
            Box::new(PanickingHostCollector),
            Box::new(StubGpuCollector {
                section: GpuSectionMetrics::default(),
            }),
        );
        for _ in 0..40 {
            if panic_store.current().sampled_at.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let panicked = panic_store.current();
        assert_eq!(panicked.status, MetricAvailability::Unavailable);
        assert!(panicked.sampled_at.is_some());
        assert_eq!(panicked.cpu.usage_percent, None);
        assert!(
            panicked
                .cpu
                .error
                .as_deref()
                .is_some_and(|e| e.contains("boom during host collection"))
        );
        drop(panic_sampler);
    }
}
