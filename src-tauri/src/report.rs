//! Builds the self-contained `report.html` (summary statistics, charts and
//! top processes). Chart.js is embedded so the report works offline.

use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

use crate::process::ProcessStat;
use crate::session::{Sample, SessionMeta};

const TEMPLATE: &str = include_str!("report_template.html");
const CHART_JS: &str = include_str!("../../ui/chart.umd.js");
/// Charts are downsampled to at most this many points; statistics use every sample.
const MAX_POINTS: usize = 1500;

type Getter = Box<dyn Fn(&Sample) -> Option<f64>>;

struct Metric {
    key: String,
    group: String,
    label: String,
    unit: &'static str,
    get: Getter,
}

#[derive(Serialize)]
struct Stat {
    group: String,
    label: String,
    unit: &'static str,
    min: f64,
    avg: f64,
    p95: f64,
    max: f64,
}

fn metric(key: &str, group: &str, label: &str, unit: &'static str, get: Getter) -> Metric {
    Metric { key: key.into(), group: group.into(), label: label.into(), unit, get }
}

fn metrics(meta: &SessionMeta) -> Vec<Metric> {
    let mut m = Vec::new();
    if meta.target.is_some() {
        let p = |f: fn(&crate::process::ProcessSample) -> f64| -> Getter {
            Box::new(move |s: &Sample| s.proc.as_ref().filter(|p| p.alive).map(f))
        };
        let g = "Process";
        m.push(metric("p_cpu", g, "CPU usage (% of whole CPU)", "%", p(|p| p.cpu)));
        m.push(metric("p_ws", g, "RAM – working set", "MB", p(|p| p.working_set_mb)));
        m.push(metric("p_private", g, "RAM – private bytes", "MB", p(|p| p.private_mb)));
        m.push(metric("p_gpu", g, "GPU usage", "%", p(|p| p.gpu.util)));
        m.push(metric("p_gpu3d", g, "GPU 3D", "%", p(|p| p.gpu.d3)));
        m.push(metric("p_gpucompute", g, "GPU compute", "%", p(|p| p.gpu.compute)));
        m.push(metric("p_gpudecode", g, "GPU video decode", "%", p(|p| p.gpu.decode)));
        m.push(metric("p_gpuencode", g, "GPU video encode", "%", p(|p| p.gpu.encode)));
        m.push(metric("p_vram", g, "GPU dedicated memory", "MB", p(|p| p.gpu.dedicated_mb)));
        m.push(metric("p_shared", g, "GPU shared memory", "MB", p(|p| p.gpu.shared_mb)));
        if !meta.system.npus.is_empty() {
            m.push(metric("p_npu", g, "NPU usage", "%", p(|p| p.npu.util)));
            m.push(metric("p_npumem", g, "NPU memory", "MB", p(|p| p.npu.dedicated_mb + p.npu.shared_mb)));
        }
        m.push(metric("p_ior", g, "I/O read", "MB/s", p(|p| p.io_read_mbs)));
        m.push(metric("p_iow", g, "I/O write", "MB/s", p(|p| p.io_write_mbs)));
        m.push(metric("p_threads", g, "Threads", "", p(|p| p.threads as f64)));
        m.push(metric("p_handles", g, "Handles", "", p(|p| p.handles as f64)));
        m.push(metric("p_count", g, "Processes in group", "", p(|p| p.count as f64)));
    }
    let g = "CPU";
    m.push(metric("cpu", g, "CPU usage", "%", Box::new(|s| s.sys.cpu)));
    m.push(metric("mhz", g, "CPU clock speed", "MHz", Box::new(|s| s.sys.cpu_mhz)));
    let g = "Memory";
    m.push(metric("ram", g, "RAM used", "MB", Box::new(|s| s.sys.ram_used_mb)));
    m.push(metric("ram_pct", g, "RAM used", "%", Box::new(|s| s.sys.ram_pct)));
    m.push(metric("commit", g, "Committed memory", "MB", Box::new(|s| s.sys.commit_mb)));
    m.push(metric("pagefile", g, "Page file used", "%", Box::new(|s| s.sys.pagefile_pct)));
    for (i, a) in meta.system.gpus.iter().enumerate() {
        let g = format!("GPU {i} – {}", a.name);
        let gpu = move |f: fn(&crate::gpu::GpuMetrics) -> f64| -> Getter {
            Box::new(move |s: &Sample| s.sys.gpus.get(i).map(f))
        };
        m.push(metric(&format!("g{i}_util"), &g, "GPU usage", "%", gpu(|g| g.util)));
        m.push(metric(&format!("g{i}_3d"), &g, "3D", "%", gpu(|g| g.d3)));
        m.push(metric(&format!("g{i}_compute"), &g, "Compute", "%", gpu(|g| g.compute)));
        m.push(metric(&format!("g{i}_decode"), &g, "Video decode", "%", gpu(|g| g.decode)));
        m.push(metric(&format!("g{i}_encode"), &g, "Video encode", "%", gpu(|g| g.encode)));
        m.push(metric(&format!("g{i}_copy"), &g, "Copy", "%", gpu(|g| g.copy)));
        m.push(metric(&format!("g{i}_ded"), &g, "Dedicated memory (VRAM)", "MB", gpu(|g| g.dedicated_mb)));
        m.push(metric(&format!("g{i}_shared"), &g, "Shared GPU memory", "MB", gpu(|g| g.shared_mb)));
    }
    for (i, a) in meta.system.npus.iter().enumerate() {
        let g = format!("NPU {i} – {}", a.name);
        let npu = move |f: fn(&crate::gpu::GpuMetrics) -> f64| -> Getter {
            Box::new(move |s: &Sample| s.sys.npus.get(i).map(f))
        };
        m.push(metric(&format!("n{i}_util"), &g, "NPU usage", "%", npu(|n| n.util)));
        m.push(metric(&format!("n{i}_mem"), &g, "NPU memory", "MB", npu(|n| n.dedicated_mb + n.shared_mb)));
    }
    let g = "Disk";
    m.push(metric("disk_r", g, "Read", "MB/s", Box::new(|s| s.sys.disk_read_mbs)));
    m.push(metric("disk_w", g, "Write", "MB/s", Box::new(|s| s.sys.disk_write_mbs)));
    m.push(metric("disk_act", g, "Active time (busiest disk)", "%", Box::new(|s| s.sys.disk_active_pct)));
    let g = "Network";
    m.push(metric("net_d", g, "Download", "Mbit/s", Box::new(|s| s.sys.net_down_mbit)));
    m.push(metric("net_u", g, "Upload", "Mbit/s", Box::new(|s| s.sys.net_up_mbit)));
    m.push(metric("battery", "Battery", "Charge", "%", Box::new(|s| s.sys.battery_pct)));
    m
}

fn chart(title: &str, unit: &str, max: Option<f64>, series: &[(&str, String)]) -> Value {
    json!({
        "title": title,
        "unit": unit,
        "max": max,
        "series": series.iter().map(|(label, key)| json!({"label": label, "key": key})).collect::<Vec<_>>(),
    })
}

fn charts(meta: &SessionMeta) -> Vec<Value> {
    let mut c = Vec::new();
    let k = |s: &str| s.to_string();
    if meta.target.is_some() {
        c.push(chart("Process CPU vs whole system", "%", Some(100.0), &[("Process", k("p_cpu")), ("Whole system", k("cpu"))]));
        c.push(chart("Process memory", "MB", None, &[("Working set", k("p_ws")), ("Private bytes", k("p_private"))]));
        c.push(chart(
            "Process GPU usage",
            "%",
            Some(100.0),
            &[("Total", k("p_gpu")), ("3D", k("p_gpu3d")), ("Compute", k("p_gpucompute")), ("Video decode", k("p_gpudecode")), ("Video encode", k("p_gpuencode"))],
        ));
        c.push(chart("Process GPU memory", "MB", None, &[("Dedicated", k("p_vram")), ("Shared", k("p_shared"))]));
        if !meta.system.npus.is_empty() {
            c.push(chart("Process NPU usage", "%", Some(100.0), &[("NPU", k("p_npu"))]));
            c.push(chart("Process NPU memory", "MB", None, &[("NPU memory", k("p_npumem"))]));
        }
        c.push(chart("Process I/O", "MB/s", None, &[("Read", k("p_ior")), ("Write", k("p_iow"))]));
        c.push(chart("Process threads and handles", "", None, &[("Threads", k("p_threads")), ("Handles", k("p_handles"))]));
    }
    c.push(chart("CPU usage", "%", Some(100.0), &[("CPU", k("cpu"))]));
    c.push(chart("CPU clock speed", "MHz", None, &[("Clock", k("mhz"))]));
    c.push(chart("Memory", "MB", None, &[("RAM used", k("ram")), ("Committed", k("commit"))]));
    for (i, a) in meta.system.gpus.iter().enumerate() {
        c.push(chart(
            &format!("GPU {i} usage – {}", a.name),
            "%",
            Some(100.0),
            &[
                ("Total", format!("g{i}_util")),
                ("3D", format!("g{i}_3d")),
                ("Compute", format!("g{i}_compute")),
                ("Video decode", format!("g{i}_decode")),
                ("Video encode", format!("g{i}_encode")),
            ],
        ));
        c.push(chart(
            &format!("GPU {i} memory – {}", a.name),
            "MB",
            None,
            &[("Dedicated (VRAM)", format!("g{i}_ded")), ("Shared", format!("g{i}_shared"))],
        ));
    }
    for (i, a) in meta.system.npus.iter().enumerate() {
        c.push(chart(&format!("NPU {i} usage – {}", a.name), "%", Some(100.0), &[("NPU", format!("n{i}_util"))]));
        c.push(chart(&format!("NPU {i} memory – {}", a.name), "MB", None, &[("NPU memory", format!("n{i}_mem"))]));
    }
    c.push(chart("Disk", "MB/s", None, &[("Read", k("disk_r")), ("Write", k("disk_w"))]));
    c.push(chart("Network", "Mbit/s", None, &[("Download", k("net_d")), ("Upload", k("net_u"))]));
    c
}

fn stats_of(values: &mut [f64]) -> Option<(f64, f64, f64, f64)> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let n = values.len();
    let avg = values.iter().sum::<f64>() / n as f64;
    let p95 = values[((n as f64 * 0.95).ceil() as usize).clamp(1, n) - 1];
    Some((values[0], avg, p95, values[n - 1]))
}

/// Averages consecutive samples into at most `MAX_POINTS` buckets.
fn downsample(t: &[f64], v: &[Option<f64>]) -> (Vec<f64>, Vec<Option<f64>>) {
    let bucket = t.len().div_ceil(MAX_POINTS).max(1);
    let mut ot = Vec::new();
    let mut ov = Vec::new();
    for (tc, vc) in t.chunks(bucket).zip(v.chunks(bucket)) {
        ot.push(tc.iter().sum::<f64>() / tc.len() as f64);
        let some: Vec<f64> = vc.iter().flatten().copied().collect();
        ov.push((!some.is_empty()).then(|| some.iter().sum::<f64>() / some.len() as f64));
    }
    (ot, ov)
}

fn round(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn write(path: &Path, meta: &SessionMeta, samples: &[Sample], procs: &[ProcessStat]) -> Result<(), String> {
    let metrics = metrics(meta);
    let t: Vec<f64> = samples.iter().map(|s| s.t).collect();

    let mut stats = Vec::new();
    let mut series = serde_json::Map::new();
    let mut chart_t = Vec::new();
    for m in &metrics {
        let values: Vec<Option<f64>> = samples.iter().map(|s| (m.get)(s)).collect();
        let mut present: Vec<f64> = values.iter().flatten().copied().collect();
        if let Some((min, avg, p95, max)) = stats_of(&mut present) {
            stats.push(Stat { group: m.group.clone(), label: m.label.clone(), unit: m.unit, min, avg, p95, max });
        }
        let (dt, dv) = downsample(&t, &values);
        chart_t = dt;
        series.insert(m.key.clone(), json!(dv.into_iter().map(|v| v.map(round)).collect::<Vec<_>>()));
    }

    let cores = meta.system.logical_cores;
    let core_avgs: Vec<f64> = (0..cores)
        .map(|i| {
            let v: Vec<f64> = samples.iter().filter_map(|s| s.sys.cores.get(i).copied()).collect();
            if v.is_empty() { 0.0 } else { round(v.iter().sum::<f64>() / v.len() as f64) }
        })
        .collect();

    let total = samples.len().max(1) as f64;
    let rows: Vec<Value> = procs
        .iter()
        .map(|p| {
            json!({
                "pid": p.pid,
                "name": p.name,
                "avg_cpu": round(p.cpu_sum / total),
                "max_cpu": round(p.cpu_max),
                "avg_ram": round(p.ram_sum / p.samples.max(1) as f64),
                "max_ram": round(p.ram_max),
                "avg_gpu": round(p.gpu_sum / total),
                "max_gpu": round(p.gpu_max),
                "vram_max": round(p.vram_max),
                "avg_npu": round(p.npu_sum / total),
                "max_npu": round(p.npu_max),
                "io_mb": round(p.io_mb),
                "running_pct": round(100.0 * p.samples as f64 / total),
            })
        })
        .collect();
    let top_by = |field: &str| -> Vec<Value> {
        let mut r = rows.clone();
        r.sort_by(|a, b| b[field].as_f64().unwrap_or(0.0).total_cmp(&a[field].as_f64().unwrap_or(0.0)));
        r.into_iter().filter(|v| v[field].as_f64().unwrap_or(0.0) > 0.0).take(10).collect()
    };

    let data = json!({
        "meta": meta,
        "stats": stats,
        "charts": charts(meta),
        "t": chart_t.into_iter().map(round).collect::<Vec<_>>(),
        "series": series,
        "cores": core_avgs,
        "top": {
            "cpu": top_by("avg_cpu"),
            "ram": top_by("max_ram"),
            "gpu": top_by("avg_gpu"),
            "npu": top_by("avg_npu"),
        },
        "members": if meta.target.is_some() { rows.clone() } else { Vec::new() },
    });

    // Keep "</script>" inside JSON strings from closing the script tag.
    let data = serde_json::to_string(&data).map_err(|e| e.to_string())?.replace("</", "<\\/");
    let title = match &meta.target {
        Some(t) => format!("{} – {}", t.name, meta.started_at),
        None => format!("Whole system – {}", meta.started_at),
    };
    let html = TEMPLATE
        .replace("__TITLE__", &html_escape(&title))
        .replace("__CHART_JS__", CHART_JS)
        .replace("__REPORT_DATA__", &data);
    std::fs::write(path, html).map_err(|e| format!("Cannot write report: {e}"))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_and_average() {
        let mut v: Vec<f64> = (1..=100).map(|x| x as f64).collect();
        let (min, avg, p95, max) = stats_of(&mut v).unwrap();
        assert_eq!((min, avg, p95, max), (1.0, 50.5, 95.0, 100.0));
    }

    #[test]
    fn downsample_caps_points() {
        let t: Vec<f64> = (0..10_000).map(|x| x as f64).collect();
        let v: Vec<Option<f64>> = t.iter().map(|&x| Some(x)).collect();
        let (dt, dv) = downsample(&t, &v);
        assert!(dt.len() <= MAX_POINTS && dt.len() == dv.len());
    }
}
