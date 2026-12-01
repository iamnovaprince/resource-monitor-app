//! Per-process metrics: the process picker list, single-process tracking
//! (optionally with child processes) and the "top processes" table.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::gpu::{GpuMetrics, GpuSnapshot};

const MB: f64 = 1024.0 * 1024.0;

/// What to monitor in single-process mode.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TargetSpec {
    pub pid: u32,
    pub name: String,
    /// Follow every process with this name, re-attaching if it restarts.
    pub by_name: bool,
    pub include_children: bool,
    pub stop_on_exit: bool,
}

#[derive(Serialize, Clone)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub exe: String,
    pub cpu: f64,
    pub memory_mb: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProcessSample {
    pub alive: bool,
    pub count: usize,
    /// Percentage of the whole machine's CPU capacity.
    pub cpu: f64,
    pub working_set_mb: f64,
    pub private_mb: f64,
    pub gpu: GpuMetrics,
    #[serde(default)]
    pub npu: GpuMetrics,
    pub io_read_mbs: f64,
    pub io_write_mbs: f64,
    pub threads: u64,
    pub handles: u64,
}

/// Running totals for one process over a session.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProcessStat {
    pub pid: u32,
    pub name: String,
    pub samples: u64,
    pub cpu_sum: f64,
    pub cpu_max: f64,
    pub ram_sum: f64,
    pub ram_max: f64,
    pub gpu_sum: f64,
    pub gpu_max: f64,
    pub vram_max: f64,
    #[serde(default)]
    pub npu_sum: f64,
    #[serde(default)]
    pub npu_max: f64,
    pub io_mb: f64,
}

pub struct Tracker {
    sys: System,
    logical_cpus: f64,
    last_refresh: Instant,
}

impl Tracker {
    pub fn new() -> Self {
        let mut t = Self {
            sys: System::new(),
            logical_cpus: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64,
            last_refresh: Instant::now(),
        };
        t.refresh();
        t
    }

    /// Refreshes all processes and returns seconds since the previous refresh.
    pub fn refresh(&mut self) -> f64 {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage()
                .with_exe(UpdateKind::OnlyIfNotSet),
        );
        let now = Instant::now();
        let dt = now.duration_since(self.last_refresh).as_secs_f64().max(0.001);
        self.last_refresh = now;
        dt
    }

    pub fn list(&self) -> Vec<ProcessEntry> {
        let mut list: Vec<ProcessEntry> = self
            .sys
            .processes()
            .iter()
            .filter(|(pid, _)| pid.as_u32() != 0)
            .map(|(pid, p)| ProcessEntry {
                pid: pid.as_u32(),
                parent: p.parent().map(|p| p.as_u32()),
                name: p.name().to_string_lossy().into_owned(),
                exe: p.exe().map(|e| e.display().to_string()).unwrap_or_default(),
                cpu: p.cpu_usage() as f64 / self.logical_cpus,
                memory_mb: p.memory() as f64 / MB,
            })
            .collect();
        list.sort_by(|a, b| b.memory_mb.total_cmp(&a.memory_mb));
        list
    }

    pub fn start_time(&self, pid: u32) -> Option<u64> {
        self.sys.process(Pid::from_u32(pid)).map(|p| p.start_time())
    }

    /// The processes that make up the target right now.
    pub fn members(&self, spec: &TargetSpec, pinned_start: Option<u64>) -> Vec<u32> {
        let procs = self.sys.processes();
        let roots: Vec<Pid> = if spec.by_name {
            procs
                .iter()
                .filter(|(_, p)| p.name().to_string_lossy().eq_ignore_ascii_case(&spec.name))
                .map(|(pid, _)| *pid)
                .collect()
        } else {
            let pid = Pid::from_u32(spec.pid);
            match procs.get(&pid) {
                // The start time check stops a reused PID being mistaken for the target.
                Some(p) if Some(p.start_time()) == pinned_start => vec![pid],
                _ => vec![],
            }
        };
        if !spec.include_children {
            return roots.iter().map(|p| p.as_u32()).collect();
        }
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        for (pid, p) in procs {
            if let Some(parent) = p.parent() {
                children.entry(parent).or_default().push(*pid);
            }
        }
        let mut seen: HashSet<Pid> = roots.iter().copied().collect();
        let mut queue: VecDeque<Pid> = roots.into_iter().collect();
        while let Some(pid) = queue.pop_front() {
            let parent_start = procs.get(&pid).map(|p| p.start_time()).unwrap_or(0);
            for child in children.get(&pid).into_iter().flatten() {
                // A child cannot be older than its parent; if it is, the parent PID was reused.
                let older = procs.get(child).is_some_and(|c| c.start_time() < parent_start);
                if !older && seen.insert(*child) {
                    queue.push_back(*child);
                }
            }
        }
        seen.into_iter().map(|p| p.as_u32()).collect()
    }

    pub fn sample(&self, pids: &[u32], gpu: &GpuSnapshot, dt: f64) -> ProcessSample {
        let mut s = ProcessSample {
            alive: !pids.is_empty(),
            count: pids.len(),
            gpu: gpu.for_pids(pids, gpu.gpus()),
            npu: gpu.for_pids(pids, gpu.npus()),
            ..Default::default()
        };
        let threads = if pids.is_empty() { HashMap::new() } else { thread_counts() };
        for &pid in pids {
            if let Some(p) = self.sys.process(Pid::from_u32(pid)) {
                s.cpu += p.cpu_usage() as f64 / self.logical_cpus;
                s.working_set_mb += p.memory() as f64 / MB;
                let io = p.disk_usage();
                s.io_read_mbs += io.read_bytes as f64 / MB / dt;
                s.io_write_mbs += io.written_bytes as f64 / MB / dt;
            }
            let (private, handles) = private_and_handles(pid);
            s.private_mb += private;
            s.handles += handles;
            s.threads += threads.get(&pid).copied().unwrap_or(0);
        }
        s.cpu = s.cpu.min(100.0);
        s
    }

    /// Adds this tick's figures to the running totals. `only` limits it to a set of pids.
    pub fn accumulate(
        &self,
        stats: &mut HashMap<u32, ProcessStat>,
        gpu: &GpuSnapshot,
        only: Option<&[u32]>,
    ) {
        let mut add = |pid: Pid, p: &sysinfo::Process| {
            let pid_u = pid.as_u32();
            if pid_u == 0 {
                return;
            }
            let st = stats.entry(pid_u).or_insert_with(|| ProcessStat {
                pid: pid_u,
                name: p.name().to_string_lossy().into_owned(),
                ..Default::default()
            });
            let cpu = p.cpu_usage() as f64 / self.logical_cpus;
            let ram = p.memory() as f64 / MB;
            let g = gpu.pid_util(pid_u, gpu.gpus());
            let n = gpu.pid_util(pid_u, gpu.npus());
            let io = p.disk_usage();
            st.samples += 1;
            st.cpu_sum += cpu;
            st.cpu_max = st.cpu_max.max(cpu);
            st.ram_sum += ram;
            st.ram_max = st.ram_max.max(ram);
            st.gpu_sum += g;
            st.gpu_max = st.gpu_max.max(g);
            st.vram_max = st.vram_max.max(gpu.pid_memory(pid_u, gpu.gpus()));
            st.npu_sum += n;
            st.npu_max = st.npu_max.max(n);
            st.io_mb += (io.read_bytes + io.written_bytes) as f64 / MB;
        };
        match only {
            Some(pids) => {
                for &pid in pids {
                    let pid = Pid::from_u32(pid);
                    if let Some(p) = self.sys.process(pid) {
                        add(pid, p);
                    }
                }
            }
            None => {
                for (pid, p) in self.sys.processes() {
                    add(*pid, p);
                }
            }
        }
    }
}

fn private_and_handles(pid: u32) -> (f64, u64) {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (0.0, 0);
        };
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let private = if GetProcessMemoryInfo(
            h,
            &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        )
        .is_ok()
        {
            pmc.PrivateUsage as f64 / MB
        } else {
            0.0
        };
        let mut handles = 0u32;
        let _ = GetProcessHandleCount(h, &mut handles);
        let _ = CloseHandle(h);
        (private, handles as u64)
    }
}

fn thread_counts() -> HashMap<u32, u64> {
    let mut out = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                out.insert(entry.th32ProcessID, entry.cntThreads as u64);
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}
