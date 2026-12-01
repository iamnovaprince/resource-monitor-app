//! A recording session: samples on a background thread, streams every
//! sample to `samples.csv`, and writes `session.json` + `report.html` at the end.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::process::{ProcessSample, ProcessStat, TargetSpec, Tracker};
use crate::report;
use crate::system::{SystemCollector, SystemInfo, SystemSample};

#[derive(Deserialize, Clone, Debug)]
pub struct SessionConfig {
    pub interval_ms: u64,
    pub target: Option<TargetSpec>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionMeta {
    pub id: String,
    /// "system" or "process"
    pub mode: String,
    pub target: Option<TargetSpec>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_s: f64,
    pub interval_ms: u64,
    pub samples: usize,
    pub end_reason: Option<String>,
    pub system: SystemInfo,
    pub dir: String,
    pub report: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Sample {
    pub t: f64,
    pub time: String,
    pub sys: SystemSample,
    pub proc: Option<ProcessSample>,
}

pub struct Running {
    pub meta: SessionMeta,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Result<SessionMeta, String>>,
}

impl Running {
    pub fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    pub fn stop(self) -> Result<SessionMeta, String> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().map_err(|_| "Recording thread crashed".to_string())?
    }
}

pub fn start(
    app: AppHandle,
    base: &Path,
    system: SystemInfo,
    config: SessionConfig,
) -> Result<Running, String> {
    let interval_ms = config.interval_ms.clamp(250, 60_000);
    let now = chrono::Local::now();
    let mut id = now.format("%Y-%m-%d_%H-%M-%S").to_string();
    if let Some(t) = &config.target {
        let stem = t.name.trim_end_matches(".exe").trim_end_matches(".EXE");
        let safe: String = stem
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .take(40)
            .collect();
        id.push('_');
        id.push_str(&safe);
    }
    let dir = base.join("sessions").join(&id);
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;

    let tracker = Tracker::new();
    let pinned_start = match &config.target {
        Some(t) if !t.by_name => Some(
            tracker
                .start_time(t.pid)
                .ok_or_else(|| format!("Process {} (PID {}) is no longer running", t.name, t.pid))?,
        ),
        _ => None,
    };

    let meta = SessionMeta {
        id,
        mode: if config.target.is_some() { "process" } else { "system" }.into(),
        target: config.target.clone(),
        started_at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        ended_at: None,
        duration_s: 0.0,
        interval_ms,
        samples: 0,
        end_reason: None,
        system,
        dir: dir.display().to_string(),
        report: None,
    };
    write_meta(&dir, &meta)?;

    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let stop = stop.clone();
        let meta = meta.clone();
        std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                let on_sample = |s: &Sample| {
                    let _ = app.emit("sample", s);
                };
                let result = record(meta, tracker, pinned_start, &stop, &on_sample);
                match &result {
                    Ok(meta) => {
                        let _ = app.emit("session-ended", meta);
                    }
                    Err(e) => {
                        let _ = app.emit("session-error", e);
                    }
                }
                result
            })
            .map_err(|e| e.to_string())?
    };
    Ok(Running { meta, stop, handle })
}

fn record(
    mut meta: SessionMeta,
    mut tracker: Tracker,
    pinned_start: Option<u64>,
    stop: &AtomicBool,
    on_sample: &dyn Fn(&Sample),
) -> Result<SessionMeta, String> {
    let dir = PathBuf::from(&meta.dir);
    let collector = SystemCollector::new(&meta.system.gpus, &meta.system.npus)?;
    let cols = Columns {
        cores: meta.system.logical_cores,
        gpus: meta.system.gpus.len(),
        npus: meta.system.npus.len(),
    };
    let target = meta.target.clone();

    let file = File::create(dir.join("samples.csv")).map_err(|e| e.to_string())?;
    let mut csv = BufWriter::new(file);
    writeln!(csv, "{}", csv_header(&cols, target.is_some())).map_err(|e| e.to_string())?;

    // Rate counters need a first reading to measure against.
    collector.collect();
    tracker.refresh();

    let interval = Duration::from_millis(meta.interval_ms);
    let start = Instant::now();
    let mut next = start + interval;
    let mut samples: Vec<Sample> = Vec::new();
    let mut stats: HashMap<u32, ProcessStat> = HashMap::new();
    let mut seen_alive = false;
    let mut end_reason = "Stopped by user".to_string();

    'outer: loop {
        while Instant::now() < next {
            if stop.load(Ordering::SeqCst) {
                break 'outer;
            }
            std::thread::sleep((next - Instant::now()).min(Duration::from_millis(50)));
        }
        // If the machine stalled (sleep, heavy load) skip missed ticks instead of bursting.
        next += interval;
        while next < Instant::now() {
            next += interval;
        }

        let (sys, gpu) = collector.collect();
        let dt = tracker.refresh();
        let proc = target.as_ref().map(|spec| {
            let pids = tracker.members(spec, pinned_start);
            tracker.accumulate(&mut stats, &gpu, Some(&pids));
            tracker.sample(&pids, &gpu, dt)
        });
        if target.is_none() {
            tracker.accumulate(&mut stats, &gpu, None);
        }

        let sample = Sample {
            t: start.elapsed().as_secs_f64(),
            time: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            sys,
            proc,
        };
        writeln!(csv, "{}", csv_row(&sample, &cols)).map_err(|e| e.to_string())?;
        csv.flush().map_err(|e| e.to_string())?;
        on_sample(&sample);

        let alive = sample.proc.as_ref().map(|p| p.alive);
        samples.push(sample);

        if let (Some(alive), Some(spec)) = (alive, &target) {
            seen_alive |= alive;
            if spec.stop_on_exit && seen_alive && !alive {
                end_reason = format!("{} exited", spec.name);
                break;
            }
            if !spec.by_name && !alive {
                end_reason = format!("{} (PID {}) exited", spec.name, spec.pid);
                break;
            }
        }
    }

    meta.ended_at = Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
    meta.duration_s = start.elapsed().as_secs_f64();
    meta.samples = samples.len();
    meta.end_reason = Some(end_reason);
    let report_path = dir.join("report.html");
    let mut stats: Vec<ProcessStat> = stats.into_values().collect();
    stats.sort_by(|a, b| b.cpu_sum.total_cmp(&a.cpu_sum));
    report::write(&report_path, &meta, &samples, &stats)?;
    meta.report = Some(report_path.display().to_string());
    write_meta(&dir, &meta)?;
    Ok(meta)
}

pub fn write_meta(dir: &Path, meta: &SessionMeta) -> Result<(), String> {
    let json = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    fs::write(dir.join("session.json"), json).map_err(|e| e.to_string())
}

pub fn list(base: &Path) -> Vec<SessionMeta> {
    let mut out: Vec<SessionMeta> = fs::read_dir(base.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| fs::read_to_string(e.path().join("session.json")).ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    out.sort_by(|a: &SessionMeta, b| b.id.cmp(&a.id));
    out
}

/// Number of per-core, per-GPU and per-NPU column groups in the CSV.
struct Columns {
    cores: usize,
    gpus: usize,
    npus: usize,
}

fn csv_header(cols: &Columns, process: bool) -> String {
    let mut h: Vec<String> = [
        "time_s", "timestamp", "cpu_pct", "cpu_mhz",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    h.extend((0..cols.cores).map(|i| format!("core{i}_pct")));
    h.extend(
        [
            "ram_used_mb", "ram_pct", "commit_mb", "commit_limit_mb", "pagefile_pct",
            "disk_read_mb_s", "disk_write_mb_s", "disk_active_pct",
            "net_down_mbit_s", "net_up_mbit_s", "battery_pct", "on_ac",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    for i in 0..cols.gpus {
        for f in ["util_pct", "3d_pct", "compute_pct", "decode_pct", "encode_pct", "copy_pct", "dedicated_mb", "shared_mb"] {
            h.push(format!("gpu{i}_{f}"));
        }
    }
    for i in 0..cols.npus {
        for f in ["util_pct", "dedicated_mb", "shared_mb"] {
            h.push(format!("npu{i}_{f}"));
        }
    }
    if process {
        h.extend(
            [
                "proc_running", "proc_count", "proc_cpu_pct", "proc_working_set_mb", "proc_private_mb",
                "proc_gpu_util_pct", "proc_gpu_3d_pct", "proc_gpu_compute_pct", "proc_gpu_decode_pct",
                "proc_gpu_encode_pct", "proc_gpu_dedicated_mb", "proc_gpu_shared_mb",
                "proc_io_read_mb_s", "proc_io_write_mb_s", "proc_threads", "proc_handles",
            ]
            .iter()
            .map(|s| s.to_string()),
        );
        if cols.npus > 0 {
            h.extend(["proc_npu_util_pct", "proc_npu_dedicated_mb", "proc_npu_shared_mb"].map(String::from));
        }
    }
    h.join(",")
}

fn csv_row(s: &Sample, cols: &Columns) -> String {
    let f = |v: f64| format!("{v:.2}");
    let o = |v: Option<f64>| v.map(f).unwrap_or_default();
    let mut r = vec![format!("{:.3}", s.t), s.time.clone(), o(s.sys.cpu), o(s.sys.cpu_mhz)];
    r.extend((0..cols.cores).map(|i| o(s.sys.cores.get(i).copied())));
    r.extend([
        o(s.sys.ram_used_mb), o(s.sys.ram_pct), o(s.sys.commit_mb), o(s.sys.commit_limit_mb),
        o(s.sys.pagefile_pct), o(s.sys.disk_read_mbs), o(s.sys.disk_write_mbs), o(s.sys.disk_active_pct),
        o(s.sys.net_down_mbit), o(s.sys.net_up_mbit), o(s.sys.battery_pct),
        s.sys.on_ac.map(|a| (a as u8).to_string()).unwrap_or_default(),
    ]);
    for i in 0..cols.gpus {
        let g = s.sys.gpus.get(i).cloned().unwrap_or_default();
        r.extend([g.util, g.d3, g.compute, g.decode, g.encode, g.copy, g.dedicated_mb, g.shared_mb].map(f));
    }
    for i in 0..cols.npus {
        let n = s.sys.npus.get(i).cloned().unwrap_or_default();
        r.extend([n.util, n.dedicated_mb, n.shared_mb].map(f));
    }
    if let Some(p) = &s.proc {
        r.push((p.alive as u8).to_string());
        r.push(p.count.to_string());
        r.extend(
            [
                p.cpu, p.working_set_mb, p.private_mb, p.gpu.util, p.gpu.d3, p.gpu.compute, p.gpu.decode,
                p.gpu.encode, p.gpu.dedicated_mb, p.gpu.shared_mb, p.io_read_mbs, p.io_write_mbs,
            ]
            .map(f),
        );
        r.push(p.threads.to_string());
        r.push(p.handles.to_string());
        if cols.npus > 0 {
            r.extend([p.npu.util, p.npu.dedicated_mb, p.npu.shared_mb].map(f));
        }
    }
    r.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_for(dir: &Path, target: Option<TargetSpec>) -> SessionMeta {
        fs::create_dir_all(dir).unwrap();
        SessionMeta {
            id: "test".into(),
            mode: if target.is_some() { "process" } else { "system" }.into(),
            target,
            started_at: "now".into(),
            ended_at: None,
            duration_s: 0.0,
            interval_ms: 500,
            samples: 0,
            end_reason: None,
            system: SystemInfo::detect(),
            dir: dir.display().to_string(),
            report: None,
        }
    }

    fn run_for(meta: SessionMeta, pinned: Option<u64>, secs: u64) -> (SessionMeta, usize) {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            s2.store(true, Ordering::SeqCst);
        });
        let count = std::cell::Cell::new(0);
        let meta = record(meta, Tracker::new(), pinned, &stop, &|_| count.set(count.get() + 1)).unwrap();
        stopper.join().unwrap();
        (meta, count.get())
    }

    /// Records real sessions; set RM_TEST_OUT to keep the output folder.
    #[test]
    fn records_system_and_process_sessions() {
        let out = std::env::var("RM_TEST_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("rm-session-test"));

        let (meta, n) = run_for(meta_for(&out.join("system"), None), None, 3);
        assert!(n >= 4, "expected samples, got {n}");
        assert_eq!(meta.samples, n);
        assert!(Path::new(meta.report.as_ref().unwrap()).exists());
        let csv = fs::read_to_string(out.join("system/samples.csv")).unwrap();
        assert_eq!(csv.lines().count(), n + 1);

        // Monitor this test process by PID while it burns some CPU.
        let pid = std::process::id();
        let tracker = Tracker::new();
        let pinned = tracker.start_time(pid);
        let spec = TargetSpec {
            pid,
            name: "test".into(),
            by_name: false,
            include_children: true,
            stop_on_exit: false,
        };
        let burn = std::thread::spawn(|| {
            let end = Instant::now() + Duration::from_secs(3);
            let mut x = 0u64;
            while Instant::now() < end {
                x = x.wrapping_mul(31).wrapping_add(7);
            }
            x
        });
        let (meta, n) = run_for(meta_for(&out.join("process"), Some(spec)), pinned, 3);
        burn.join().unwrap();
        assert!(n >= 4);
        let csv = fs::read_to_string(out.join("process/samples.csv")).unwrap();
        let header: Vec<&str> = csv.lines().next().unwrap().split(',').collect();
        let col = header.iter().position(|h| *h == "proc_cpu_pct").unwrap();
        let max_cpu = csv
            .lines()
            .skip(1)
            .filter_map(|l| l.split(',').nth(col)?.parse::<f64>().ok())
            .fold(0.0, f64::max);
        let cores = meta.system.logical_cores as f64;
        // One busy thread is about 100/cores percent of the machine.
        assert!(max_cpu > 50.0 / cores, "process CPU too low: {max_cpu}");
        println!("system + process sessions written to {}", out.display());
    }
}
