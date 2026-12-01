//! Whole-machine metrics: CPU, memory, GPU, disk, network and battery.

use serde::{Deserialize, Serialize};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::gpu::{self, Adapter, GpuMetrics, GpuSnapshot};
use crate::pdh::{Counter, Query};

const MB: f64 = 1024.0 * 1024.0;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SystemInfo {
    pub computer: String,
    pub os: String,
    pub cpu: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub ram_total_mb: f64,
    pub gpus: Vec<Adapter>,
    #[serde(default)]
    pub npus: Vec<Adapter>,
    pub app_version: String,
}

impl SystemInfo {
    pub fn detect() -> Self {
        use sysinfo::{CpuRefreshKind, RefreshKind, System};
        let sys = System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()));
        let cpu = sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .unwrap_or_else(|| "Unknown CPU".into());
        let gpus = gpu::adapters();
        Self {
            computer: System::host_name().unwrap_or_default(),
            os: System::long_os_version().unwrap_or_else(|| "Windows".into()),
            cpu,
            physical_cores: System::physical_core_count().unwrap_or(0),
            logical_cores: sys.cpus().len(),
            ram_total_mb: memory_status().map(|m| m.ullTotalPhys as f64 / MB).unwrap_or(0.0),
            npus: gpu::npus(&gpus),
            gpus,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// System-wide values for one sample. `None` means "not available here".
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SystemSample {
    pub cpu: Option<f64>,
    pub cpu_mhz: Option<f64>,
    pub cores: Vec<f64>,
    pub ram_used_mb: Option<f64>,
    pub ram_pct: Option<f64>,
    pub commit_mb: Option<f64>,
    pub commit_limit_mb: Option<f64>,
    pub pagefile_pct: Option<f64>,
    pub gpus: Vec<GpuMetrics>,
    #[serde(default)]
    pub npus: Vec<GpuMetrics>,
    pub disk_read_mbs: Option<f64>,
    pub disk_write_mbs: Option<f64>,
    pub disk_active_pct: Option<f64>,
    pub net_down_mbit: Option<f64>,
    pub net_up_mbit: Option<f64>,
    pub battery_pct: Option<f64>,
    pub on_ac: Option<bool>,
}

pub struct SystemCollector {
    query: Query,
    /// GPUs followed by NPUs.
    adapters: Vec<Adapter>,
    gpu_count: usize,
    cpu_total: Option<Counter>,
    cpu_cores: Option<Counter>,
    cpu_freq: Option<Counter>,
    cpu_perf: Option<Counter>,
    commit: Option<Counter>,
    commit_limit: Option<Counter>,
    pagefile: Option<Counter>,
    disk_read: Option<Counter>,
    disk_write: Option<Counter>,
    disk_idle: Option<Counter>,
    net_recv: Option<Counter>,
    net_sent: Option<Counter>,
    gpu_engine: Option<Counter>,
    gpu_dedicated: Option<Counter>,
    gpu_shared: Option<Counter>,
    gpu_proc_dedicated: Option<Counter>,
    gpu_proc_shared: Option<Counter>,
}

impl SystemCollector {
    pub fn new(gpus: &[Adapter], npus: &[Adapter]) -> Result<Self, String> {
        let query = Query::new().ok_or("Could not open Windows performance counters")?;
        // "% Processor Utility" is what Task Manager shows; older systems only
        // have "% Processor Time".
        let cpu_total = query
            .add(r"\Processor Information(_Total)\% Processor Utility")
            .or_else(|| query.add(r"\Processor Information(_Total)\% Processor Time"))
            .or_else(|| query.add(r"\Processor(_Total)\% Processor Time"));
        let cpu_cores = query
            .add(r"\Processor Information(*)\% Processor Utility")
            .or_else(|| query.add(r"\Processor Information(*)\% Processor Time"));
        Ok(Self {
            cpu_total,
            cpu_cores,
            cpu_freq: query.add(r"\Processor Information(_Total)\Processor Frequency"),
            cpu_perf: query.add(r"\Processor Information(_Total)\% Processor Performance"),
            commit: query.add(r"\Memory\Committed Bytes"),
            commit_limit: query.add(r"\Memory\Commit Limit"),
            pagefile: query.add(r"\Paging File(_Total)\% Usage"),
            disk_read: query.add(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec"),
            disk_write: query.add(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec"),
            disk_idle: query.add(r"\PhysicalDisk(*)\% Idle Time"),
            net_recv: query.add(r"\Network Interface(*)\Bytes Received/sec"),
            net_sent: query.add(r"\Network Interface(*)\Bytes Sent/sec"),
            gpu_engine: query.add(r"\GPU Engine(*)\Utilization Percentage"),
            gpu_dedicated: query.add(r"\GPU Adapter Memory(*)\Dedicated Usage"),
            gpu_shared: query.add(r"\GPU Adapter Memory(*)\Shared Usage"),
            gpu_proc_dedicated: query.add(r"\GPU Process Memory(*)\Dedicated Usage"),
            gpu_proc_shared: query.add(r"\GPU Process Memory(*)\Shared Usage"),
            query,
            adapters: gpus.iter().chain(npus).cloned().collect(),
            gpu_count: gpus.len(),
        })
    }

    pub fn collect(&self) -> (SystemSample, GpuSnapshot) {
        self.query.collect();
        let one = |c: &Option<Counter>| c.as_ref().and_then(Counter::value);
        let all = |c: &Option<Counter>| c.as_ref().map(Counter::values).unwrap_or_default();
        let sum = |c: &Option<Counter>| c.as_ref().map(|c| c.values().iter().map(|(_, v)| v).sum::<f64>());

        let mut s = SystemSample {
            cpu: one(&self.cpu_total).map(pct),
            cores: cores(all(&self.cpu_cores)),
            ..Default::default()
        };
        if let (Some(base), Some(perf)) = (one(&self.cpu_freq), one(&self.cpu_perf)) {
            s.cpu_mhz = Some(base * perf / 100.0);
        }

        if let Some(m) = memory_status() {
            let used = (m.ullTotalPhys - m.ullAvailPhys) as f64 / MB;
            s.ram_used_mb = Some(used);
            s.ram_pct = Some(100.0 * used / (m.ullTotalPhys as f64 / MB));
        }
        s.commit_mb = one(&self.commit).map(|v| v / MB);
        s.commit_limit_mb = one(&self.commit_limit).map(|v| v / MB);
        s.pagefile_pct = one(&self.pagefile);

        s.disk_read_mbs = one(&self.disk_read).map(|v| v / MB);
        s.disk_write_mbs = one(&self.disk_write).map(|v| v / MB);
        // Busiest physical disk, as Task Manager shows per disk.
        s.disk_active_pct = self.disk_idle.as_ref().map(|c| {
            c.values()
                .iter()
                .filter(|(name, _)| name != "_Total")
                .fold(0.0, |acc: f64, (_, idle)| acc.max(pct(100.0 - idle)))
        });
        s.net_down_mbit = sum(&self.net_recv).map(|v| v * 8.0 / 1e6);
        s.net_up_mbit = sum(&self.net_sent).map(|v| v * 8.0 / 1e6);

        let mut power = SYSTEM_POWER_STATUS::default();
        if unsafe { GetSystemPowerStatus(&mut power) }.is_ok() {
            // 128 = no battery, 255 = unknown.
            if power.BatteryFlag & 128 == 0 && power.BatteryFlag != 255 && power.BatteryLifePercent <= 100 {
                s.battery_pct = Some(power.BatteryLifePercent as f64);
            }
            if power.ACLineStatus <= 1 {
                s.on_ac = Some(power.ACLineStatus == 1);
            }
        }

        let gpu = GpuSnapshot::build(
            &self.adapters,
            self.gpu_count,
            all(&self.gpu_engine),
            all(&self.gpu_dedicated),
            all(&self.gpu_shared),
            all(&self.gpu_proc_dedicated),
            all(&self.gpu_proc_shared),
        );
        s.gpus = gpu.adapters[gpu.gpus()].to_vec();
        s.npus = gpu.adapters[gpu.npus()].to_vec();
        (s, gpu)
    }
}

fn pct(v: f64) -> f64 {
    v.clamp(0.0, 100.0)
}

/// Turns `Processor Information(*)` instances ("0,0", "0,1", ..., "_Total")
/// into per-logical-processor values ordered by group and index.
fn cores(values: Vec<(String, f64)>) -> Vec<f64> {
    let mut cores: Vec<((u32, u32), f64)> = values
        .into_iter()
        .filter(|(name, _)| !name.contains("_Total"))
        .filter_map(|(name, v)| {
            let (group, index) = name.split_once(',')?;
            Some(((group.parse().ok()?, index.parse().ok()?), pct(v)))
        })
        .collect();
    cores.sort_by_key(|(k, _)| *k);
    cores.into_iter().map(|(_, v)| v).collect()
}

fn memory_status() -> Option<MEMORYSTATUSEX> {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads real counters from this machine; run with `--nocapture` to see values.
    #[test]
    fn collects_live_values() {
        let info = SystemInfo::detect();
        println!("{info:#?}");
        let c = SystemCollector::new(&info.gpus, &info.npus).unwrap();
        c.collect();
        std::thread::sleep(std::time::Duration::from_millis(1000));
        let (s, _) = c.collect();
        println!("{s:#?}");
        assert!(s.cpu.is_some());
        assert!(s.ram_used_mb.unwrap() > 0.0);
        assert_eq!(s.cores.len(), info.logical_cores);
    }
}
