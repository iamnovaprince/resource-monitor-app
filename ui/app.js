const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

const LIVE_POINTS = 120;
let system = null;
let mode = "system";
let processes = [];
let selected = null; // { pid, name }
let session = null; // SessionMeta while recording
let timer = null;

// ---------- formatting ----------
function gb(mb) { return mb == null ? "–" : mb >= 1024 ? (mb / 1024).toFixed(1) + " GB" : Math.round(mb) + " MB"; }
function pct(v) { return v == null ? "–" : v.toFixed(0) + "%"; }
function rate(v, unit) { return v == null ? "–" : (v >= 100 ? v.toFixed(0) : v.toFixed(1)) + " " + unit; }
function clock(s) {
  s = Math.floor(s);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  return (h ? h + ":" + String(m).padStart(2, "0") : m) + ":" + String(sec).padStart(2, "0");
}
function duration(s) {
  s = Math.round(s);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
  return h ? `${h}h ${m}m` : m ? `${m}m ${s % 60}s` : `${s}s`;
}
function toast(msg) {
  const t = $("toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toast.t);
  toast.t = setTimeout(() => (t.hidden = true), 4000);
}
function showError(msg) {
  $("error").textContent = msg;
  $("error").hidden = !msg;
}

// ---------- live charts ----------
const css = getComputedStyle(document.documentElement);
Chart.defaults.color = css.getPropertyValue("--muted").trim();
Chart.defaults.borderColor = css.getPropertyValue("--line").trim();
Chart.defaults.font.family = '"Segoe UI", system-ui, sans-serif';
const palette = ["#0ea5e9", "#f97316", "#22c55e", "#a855f7", "#eab308"];

function makeChart(id, max) {
  return new Chart($(id), {
    type: "line",
    data: { labels: [], datasets: [] },
    options: {
      animation: false, maintainAspectRatio: false, interaction: { mode: "index", intersect: false },
      scales: { x: { ticks: { maxTicksLimit: 6 } }, y: { beginAtZero: true, max } },
      plugins: { legend: { labels: { boxWidth: 12 } } },
      elements: { point: { radius: 0 }, line: { borderWidth: 1.6, tension: 0.2 } },
    },
  });
}
const usageChart = makeChart("chart-usage", 100);
const memoryChart = makeChart("chart-memory", undefined);

function setSeries(chart, names) {
  chart.data.labels = [];
  chart.data.datasets = names.map((label, i) => ({ label, data: [], borderColor: palette[i], backgroundColor: palette[i] + "22", fill: i === 0 }));
  chart.update();
}
function push(chart, label, values) {
  chart.data.labels.push(label);
  values.forEach((v, i) => chart.data.datasets[i].data.push(v));
  if (chart.data.labels.length > LIVE_POINTS) {
    chart.data.labels.shift();
    chart.data.datasets.forEach((d) => d.data.shift());
  }
  chart.update();
}
function hasNpu() { return !!(system && system.npus && system.npus.length); }

function resetCharts(isProcess) {
  const npu = hasNpu();
  if (isProcess) {
    setSeries(usageChart, ["Process CPU", "Process GPU", ...(npu ? ["Process NPU"] : []), "System CPU", "System GPU"]);
    setSeries(memoryChart, ["Process RAM", "Process GPU memory", ...(npu ? ["Process NPU memory"] : [])]);
  } else {
    setSeries(usageChart, ["CPU", "GPU", ...(npu ? ["NPU"] : []), "Disk active"]);
    setSeries(memoryChart, ["RAM used", "GPU dedicated", "GPU shared", ...(npu ? ["NPU memory"] : [])]);
  }
}

// ---------- live tiles ----------
function tile(label, value, sub, fill) {
  const bar = fill == null ? "" : `<div class="bar"><div style="width:${Math.min(100, Math.max(0, fill))}%"></div></div>`;
  return `<div class="tile"><div class="label">${esc(label)}</div><div class="value">${value}</div><div class="sub" title="${esc(sub)}">${esc(sub)}</div>${bar}</div>`;
}
function sumGpu(gpus, key) { return gpus.reduce((a, g) => a + g[key], 0); }
function maxGpu(gpus, key) { return gpus.reduce((a, g) => Math.max(a, g[key]), 0); }

function renderTiles(s) {
  const sys = s ? s.sys : null;
  const gpus = sys ? sys.gpus : [];
  const ded = system ? system.gpus.reduce((a, g) => a + g.dedicated_total_mb, 0) : 0;
  const shared = system ? system.gpus.reduce((a, g) => a + g.shared_total_mb, 0) : 0;
  const html = [];
  const p = s && s.proc;
  if (p) {
    const status = p.alive ? `${p.count} process${p.count === 1 ? "" : "es"}` : "not running";
    html.push(tile("Process CPU", pct(p.cpu), status, p.cpu));
    html.push(tile("Process RAM", gb(p.working_set_mb), `private ${gb(p.private_mb)}`, system ? (100 * p.working_set_mb) / system.ram_total_mb : null));
    html.push(tile("Process GPU", pct(p.gpu.util), `3D ${pct(p.gpu.d3)} · compute ${pct(p.gpu.compute)}`, p.gpu.util));
    html.push(tile("Process GPU memory", gb(p.gpu.dedicated_mb + p.gpu.shared_mb), `dedicated ${gb(p.gpu.dedicated_mb)} · shared ${gb(p.gpu.shared_mb)}`));
    if (hasNpu() && p.npu) html.push(tile("Process NPU", pct(p.npu.util), `memory ${gb(p.npu.dedicated_mb + p.npu.shared_mb)}`, p.npu.util));
    html.push(tile("Process I/O", rate(p.io_read_mbs + p.io_write_mbs, "MB/s"), `read ${rate(p.io_read_mbs, "MB/s")} · write ${rate(p.io_write_mbs, "MB/s")}`));
    html.push(tile("Threads / handles", p.alive ? `${p.threads}` : "–", p.alive ? `${p.handles} handles` : ""));
  }
  html.push(tile("CPU", pct(sys?.cpu), sys?.cpu_mhz ? (sys.cpu_mhz / 1000).toFixed(2) + " GHz" : system?.cpu ?? "", sys?.cpu));
  html.push(tile("RAM", gb(sys?.ram_used_mb), system ? `of ${gb(system.ram_total_mb)} · ${pct(sys?.ram_pct)}` : "", sys?.ram_pct));
  html.push(tile("GPU", sys && gpus.length ? pct(maxGpu(gpus, "util")) : "–", system?.gpus.map((g) => g.name).join(", ") || "No GPU counters", sys ? maxGpu(gpus, "util") : null));
  html.push(tile("VRAM (dedicated)", sys && gpus.length ? gb(sumGpu(gpus, "dedicated_mb")) : "–", `of ${gb(ded)}`, sys && ded ? (100 * sumGpu(gpus, "dedicated_mb")) / ded : null));
  html.push(tile("Shared GPU memory", sys && gpus.length ? gb(sumGpu(gpus, "shared_mb")) : "–", `of ${gb(shared)}`, sys && shared ? (100 * sumGpu(gpus, "shared_mb")) / shared : null));
  if (hasNpu()) {
    const npus = sys ? sys.npus || [] : [];
    html.push(tile("NPU", npus.length ? pct(maxGpu(npus, "util")) : "–",
      npus.length ? `memory ${gb(sumGpu(npus, "dedicated_mb") + sumGpu(npus, "shared_mb"))} · ${system.npus.map((n) => n.name).join(", ")}` : system.npus.map((n) => n.name).join(", "),
      npus.length ? maxGpu(npus, "util") : null));
  }
  html.push(tile("Disk", sys ? rate((sys.disk_read_mbs ?? 0) + (sys.disk_write_mbs ?? 0), "MB/s") : "–", sys ? `R ${rate(sys.disk_read_mbs, "MB/s")} · W ${rate(sys.disk_write_mbs, "MB/s")}` : "", sys?.disk_active_pct));
  html.push(tile("Network", sys ? rate((sys.net_down_mbit ?? 0) + (sys.net_up_mbit ?? 0), "Mbps") : "–", sys ? `↓ ${rate(sys.net_down_mbit, "Mbps")} · ↑ ${rate(sys.net_up_mbit, "Mbps")}` : ""));
  if (sys?.battery_pct != null) html.push(tile("Battery", pct(sys.battery_pct), sys.on_ac ? "plugged in" : "on battery", sys.battery_pct));
  $("tiles").innerHTML = html.join("");
}

function onSample(s) {
  renderTiles(s);
  const label = clock(s.t);
  const sys = s.sys;
  const gpuUtil = sys.gpus.length ? maxGpu(sys.gpus, "util") : null;
  const npu = hasNpu();
  const npus = sys.npus || [];
  const only = (v) => (npu ? [v] : []);
  if (s.proc) {
    const p = s.proc;
    const alive = (v) => (p.alive ? v : null);
    push(usageChart, label, [alive(p.cpu), alive(p.gpu.util), ...only(alive(p.npu?.util)), sys.cpu, gpuUtil]);
    push(memoryChart, label, [alive(p.working_set_mb / 1024), alive((p.gpu.dedicated_mb + p.gpu.shared_mb) / 1024),
      ...only(alive(p.npu ? (p.npu.dedicated_mb + p.npu.shared_mb) / 1024 : null))]);
  } else {
    push(usageChart, label, [sys.cpu, gpuUtil, ...only(npus.length ? maxGpu(npus, "util") : null), sys.disk_active_pct]);
    push(memoryChart, label, [sys.ram_used_mb / 1024, sumGpu(sys.gpus, "dedicated_mb") / 1024, sumGpu(sys.gpus, "shared_mb") / 1024,
      ...only((sumGpu(npus, "dedicated_mb") + sumGpu(npus, "shared_mb")) / 1024)]);
  }
}

// ---------- mode & process picker ----------
function setMode(m) {
  mode = m;
  document.querySelectorAll(".segmented button").forEach((b) => b.classList.toggle("active", b.dataset.mode === m));
  $("process-setup").hidden = m !== "process";
  $("setup-hint").textContent = m === "process"
    ? "Records the selected process (and, for comparison, the whole computer)."
    : "Records CPU, RAM, GPU, VRAM, NPU, disk and network for the whole computer.";
  showError("");
  if (m === "process") loadProcesses();
}

async function loadProcesses() {
  $("refresh").disabled = true;
  try {
    processes = await invoke("list_processes");
    renderProcesses();
  } catch (e) {
    showError(String(e));
  } finally {
    $("refresh").disabled = false;
  }
}

function renderProcesses() {
  const q = $("search").value.trim().toLowerCase();
  const list = processes.filter((p) => !q || p.name.toLowerCase().includes(q) || String(p.pid) === q).slice(0, 400);
  $("proc-rows").innerHTML = list
    .map((p) => `<tr data-pid="${p.pid}" class="${selected && selected.pid === p.pid ? "selected" : ""}" title="${esc(p.exe)}">
      <td>${esc(p.name)}</td><td class="num">${p.pid}</td><td class="num">${p.cpu.toFixed(1)}%</td><td class="num">${gb(p.memory_mb)}</td></tr>`)
    .join("") || `<tr><td colspan="4" class="muted">No matching processes.</td></tr>`;
}

function selectProcess(pid) {
  const p = processes.find((x) => x.pid === pid);
  if (!p) return;
  selected = { pid: p.pid, name: p.name };
  const same = processes.filter((x) => x.name.toLowerCase() === p.name.toLowerCase()).length;
  $("target-box").innerHTML = `Selected: <b>${esc(p.name)}</b> (PID ${p.pid})` +
    (same > 1 ? ` · ${same} processes currently have this name` : "") +
    (p.exe ? `<div class="small">${esc(p.exe)}</div>` : "");
  renderProcesses();
  showError("");
}

// ---------- sessions ----------
function setRecording(meta) {
  session = meta;
  $("setup").hidden = !!meta;
  $("recording").hidden = !meta;
  clearInterval(timer);
  if (!meta) return;
  const t = meta.target;
  $("rec-target").textContent = t ? `– ${t.name}` : "– whole system";
  $("rec-detail").textContent = `Started ${meta.started_at} · sampling every ${meta.interval_ms / 1000}s` +
    (t ? ` · ${t.by_name ? "all processes with this name" : "PID " + t.pid}${t.include_children ? " + children" : ""}` : "");
  const started = Date.now();
  $("elapsed").textContent = "0:00";
  timer = setInterval(() => ($("elapsed").textContent = clock((Date.now() - started) / 1000)), 500);
}

async function start() {
  showError("");
  let target = null;
  if (mode === "process") {
    if (!selected) return showError("Select a process to monitor first.");
    target = {
      pid: selected.pid,
      name: selected.name,
      by_name: document.querySelector("input[name=track]:checked").value === "name",
      include_children: $("children").checked,
      stop_on_exit: $("stop-on-exit").checked,
    };
  }
  $("start").disabled = true;
  try {
    const meta = await invoke("start_session", { config: { interval_ms: Number($("interval").value), target } });
    resetCharts(!!target);
    renderTiles(null);
    setRecording(meta);
  } catch (e) {
    showError(String(e));
  } finally {
    $("start").disabled = false;
  }
}

async function stop() {
  $("stop").disabled = true;
  $("stop").textContent = "Creating report…";
  try {
    await invoke("stop_session");
  } catch (e) {
    // The session may already have ended by itself; "session-ended" handles the UI.
  } finally {
    $("stop").disabled = false;
    $("stop").innerHTML = "■ Stop &amp; create report";
  }
}

async function loadSessions() {
  const list = await invoke("list_sessions");
  $("sessions").innerHTML = list.length
    ? list.map((s) => `<div class="session">
        <div class="name">${esc(s.target ? s.target.name : "Whole system")}</div>
        <div class="muted small">${esc(s.started_at)}${s.ended_at ? " · " + duration(s.duration_s) : " · incomplete"}</div>
        <div class="actions">
          ${s.report ? `<button data-open="${esc(s.report)}">Report</button>` : ""}
          <button data-open="${esc(s.dir)}">Folder</button>
        </div></div>`).join("")
    : `<div class="muted small">No sessions yet.</div>`;
}

async function openPath(path) {
  try {
    await invoke("open_path", { path });
  } catch (e) {
    toast(String(e));
  }
}

// ---------- wiring ----------
document.querySelectorAll(".segmented button").forEach((b) => b.addEventListener("click", () => setMode(b.dataset.mode)));
$("search").addEventListener("input", renderProcesses);
$("refresh").addEventListener("click", loadProcesses);
$("proc-rows").addEventListener("click", (e) => {
  const row = e.target.closest("tr[data-pid]");
  if (row) selectProcess(Number(row.dataset.pid));
});
$("start").addEventListener("click", start);
$("stop").addEventListener("click", stop);
$("reload-sessions").addEventListener("click", loadSessions);
$("sessions").addEventListener("click", (e) => {
  const b = e.target.closest("button[data-open]");
  if (b) openPath(b.dataset.open);
});
$("open-folder").addEventListener("click", async () => openPath(await invoke("data_dir")));

listen("sample", (e) => onSample(e.payload));
listen("session-ended", async (e) => {
  const meta = e.payload;
  try { await invoke("stop_session"); } catch (_) { /* already collected */ }
  setRecording(null);
  await loadSessions();
  toast(`Session saved · ${meta.end_reason}`);
  if (meta.report) openPath(meta.report);
});
listen("session-error", async (e) => {
  try { await invoke("stop_session"); } catch (_) { /* already collected */ }
  setRecording(null);
  showError("Recording stopped: " + e.payload);
});

(async function init() {
  system = await invoke("system_info");
  $("sysline").textContent = [
    system.cpu,
    gb(system.ram_total_mb) + " RAM",
    ...system.gpus.map((g) => g.name),
    ...(system.npus || []).map((n) => n.name),
  ].join(" · ");
  renderTiles(null);
  resetCharts(false);
  const current = await invoke("current_session");
  if (current) {
    resetCharts(!!current.target);
    setRecording(current);
  }
  loadSessions();
})();
