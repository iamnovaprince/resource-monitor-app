# Resource Monitor

A small Windows app that records how much of your computer's resources are used during a session. Click **Start**, do your work, then click **Stop**. The app saves a report showing what was used.

It has two modes:
- **Whole system**: the whole computer.
- **Single process**: one program, optionally with its child processes. It can follow the program by name, so it picks it up again if it restarts.

## Running it

Copy `dist/ResourceMonitor.exe` to any Windows 10 (version 1709 or later) or Windows 11 PC and double-click it. It needs no installation and no admin rights.

- It needs the **Microsoft Edge WebView2 Runtime** to draw its window. This is already part of Windows 11 and up-to-date Windows 10. If it's missing, the app tells you where to download it.
- The exe isn't code-signed. The first time you run it, Windows SmartScreen may warn you. Click **More info → Run anyway**.

## What it records

These are sampled every 0.5–10 seconds (1 second by default).

| Area | Whole system | Single process |
|---|---|---|
| CPU | Total %, % per logical processor, clock speed | % of the whole CPU |
| Memory | RAM used, committed memory, page file | Working set, private bytes |
| GPU | Usage per GPU, broken down by 3D / Compute / Video decode / Video encode / Copy | The same, for the process |
| GPU memory | Dedicated VRAM and shared GPU memory | The same, for the process |
| NPU | Usage % and memory per NPU (e.g. Intel AI Boost); shown only when the PC has one | NPU usage % and memory used by the process |
| Disk | Read/write MB/s, active time of the busiest disk | I/O read/write MB/s |
| Network | Download/upload Mbit/s | Not available (see limitations) |
| Other | Battery %, plugged in or not, top processes | Threads, handles, number of processes in the group |

GPU and NPU figures come from Windows' own GPU performance counters, which are the same numbers Task Manager shows. They work with Intel, AMD and NVIDIA GPUs. NPUs are found through DXCore. This needs a Windows 11 build that supports NPUs; on older systems the NPU section is simply left out.

## Output

Each session is saved to `Documents\ResourceMonitor\sessions\<date>_<time>[_process]\`:

- `report.html` opens automatically when you stop a session. It contains:
  - Summary cards
  - Minimum / average / 95th-percentile / peak for every metric
  - Charts over time and average load per core
  - Top processes (whole-system mode) or every process in the group (process mode)

  It works offline.
- `samples.csv` holds every raw sample. It's written as the session runs, so a crash loses nothing.
- `session.json` holds the session details.

## Limitations

- Per-process network usage isn't recorded. Windows only exposes it through event tracing, which needs administrator rights.

## Building from source

Requirements:
- Rust (MSVC toolchain)
- Node.js
- Visual Studio Build Tools

To build:

```bash
npm install
```

```bash
npx tauri build
```

The exe is written to `src-tauri/target/release/resource-monitor.exe`. The C runtime is linked statically (see `src-tauri/.cargo/config.toml`), so the exe only depends on DLLs that ship with Windows.

`npx tauri build` also tries to build an installer, `src-tauri/target/release/bundle/nsis/`. The installer would also install WebView2 if it's missing. To produce it, the Tauri bundler must be able to download its NSIS toolset from GitHub.

To run the tests:

```bash
cd src-tauri && cargo test
```

The tests read real performance counters and record two short sessions.

## Code layout

| File | Purpose |
|---|---|
| `src-tauri/src/pdh.rs` | Wrapper for Windows performance counters (uses English counter names, so it works in any Windows language) |
| `src-tauri/src/gpu.rs` | GPU adapters (DXGI), NPUs (DXCore), and engine/memory usage per GPU, per NPU and per process |
| `src-tauri/src/system.rs` | Whole-system metrics |
| `src-tauri/src/process.rs` | Process list, process-group tracking, per-process metrics |
| `src-tauri/src/session.rs` | Recording thread, CSV output, session list |
| `src-tauri/src/report.rs` + `report_template.html` | HTML report |
| `src-tauri/src/lib.rs` | Tauri commands and the WebView2 check |
| `ui/` | App window (HTML/CSS/JS + Chart.js) |
