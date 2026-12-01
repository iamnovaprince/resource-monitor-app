//! GPU adapters (via DXGI), NPUs (via DXCore) and their usage (via the
//! Windows "GPU Engine", "GPU Adapter Memory" and "GPU Process Memory"
//! performance counters). These counters are vendor neutral: they cover
//! Intel, AMD and NVIDIA GPUs, and NPUs such as Intel AI Boost.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Adapter {
    pub name: String,
    /// Matches the `luid_0x..._0x...` part of performance counter instance names.
    pub luid: String,
    pub dedicated_total_mb: f64,
    pub shared_total_mb: f64,
}

/// Usage of one GPU (or of one process on the GPUs). Percentages and MB.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct GpuMetrics {
    pub util: f64,
    pub d3: f64,
    pub compute: f64,
    pub decode: f64,
    pub encode: f64,
    pub copy: f64,
    pub dedicated_mb: f64,
    pub shared_mb: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    D3,
    Compute,
    Decode,
    Encode,
    Copy,
    Other,
}

pub fn adapters() -> Vec<Adapter> {
    let mut out: Vec<Adapter> = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return out;
    };
    let mut i = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        i += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        // Skip WARP / "Microsoft Basic Render Driver".
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || desc.VendorId == 0x1414 {
            continue;
        }
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let luid = format!(
            "0x{:08x}_0x{:08x}",
            desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart
        );
        if out.iter().any(|a| a.luid == luid) {
            continue;
        }
        out.push(Adapter {
            name: String::from_utf16_lossy(&desc.Description[..len]).trim().to_string(),
            luid,
            dedicated_total_mb: desc.DedicatedVideoMemory as f64 / MB,
            shared_total_mb: desc.SharedSystemMemory as f64 / MB,
        });
    }
    out
}

/// NPUs are compute-only adapters (no graphics), listed by DXCore.
/// dxcore.dll is loaded at run time so the app still starts on Windows 10
/// builds that don't have it.
pub fn npus(gpus: &[Adapter]) -> Vec<Adapter> {
    use windows::core::{s, w, Interface, GUID, HRESULT};
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::DXCore::*;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    // Attributes from newer SDK headers that the windows crate doesn't define yet:
    // DXCORE_HARDWARE_TYPE_ATTRIBUTE_NPU, ..._COMPUTE_ACCELERATOR and
    // DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML.
    const NPU: GUID = GUID::from_u128(0xd46140c4_add7_451b_9e56_06fe8c3b58ed);
    const COMPUTE_ACCELERATOR: GUID = GUID::from_u128(0xe0b195da_58ef_4a22_90f1_1f28169cab8d);
    const GENERIC_ML: GUID = GUID::from_u128(0xb71b0d41_1088_422f_a27c_0250b7d3a988);
    type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;

    fn prop<T: Default>(a: &IDXCoreAdapter, p: DXCoreAdapterProperty) -> Option<T> {
        let mut v = T::default();
        unsafe { a.GetProperty(p, std::mem::size_of::<T>(), &mut v as *mut T as *mut c_void) }.ok()?;
        Some(v)
    }

    let mut out: Vec<Adapter> = Vec::new();
    unsafe {
        let Ok(lib) = LoadLibraryExW(w!("dxcore.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return out;
        };
        let Some(create) = GetProcAddress(lib, s!("DXCoreCreateAdapterFactory")) else {
            return out;
        };
        let create: CreateFactory = std::mem::transmute(create);
        let mut raw = std::ptr::null_mut();
        if create(&IDXCoreAdapterFactory::IID, &mut raw).is_err() || raw.is_null() {
            return out;
        }
        let factory = IDXCoreAdapterFactory::from_raw(raw);
        for attribute in [NPU, COMPUTE_ACCELERATOR, GENERIC_ML, DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE] {
            let Ok(list) = factory.CreateAdapterList::<IDXCoreAdapterList>(&[attribute]) else {
                continue;
            };
            for i in 0..list.GetAdapterCount() {
                let Ok(a) = list.GetAdapter::<IDXCoreAdapter>(i) else { continue };
                if a.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS)
                    || a.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D11_GRAPHICS)
                    || prop::<u8>(&a, IsHardware) != Some(1)
                {
                    continue;
                }
                let Some(luid) = prop::<LUID>(&a, InstanceLuid) else { continue };
                let luid = format!("0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart);
                if gpus.iter().chain(out.iter()).any(|g| g.luid == luid) {
                    continue;
                }
                let name = a
                    .GetPropertySize(DriverDescription)
                    .ok()
                    .and_then(|size| {
                        let mut buf = vec![0u8; size];
                        a.GetProperty(DriverDescription, size, buf.as_mut_ptr() as *mut c_void).ok()?;
                        let end = buf.iter().position(|&c| c == 0).unwrap_or(size);
                        Some(String::from_utf8_lossy(&buf[..end]).trim().to_string())
                    })
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "NPU".into());
                out.push(Adapter {
                    name,
                    luid,
                    dedicated_total_mb: prop::<u64>(&a, DedicatedAdapterMemory).unwrap_or(0) as f64 / MB,
                    shared_total_mb: prop::<u64>(&a, SharedSystemMemory).unwrap_or(0) as f64 / MB,
                });
            }
        }
    }
    out
}

const MB: f64 = 1024.0 * 1024.0;

/// One collection of all GPU/NPU counters, split by adapter and by process.
/// Adapter indexes follow the list passed to `build`: GPUs first, then NPUs.
#[derive(Default)]
pub struct GpuSnapshot {
    pub adapters: Vec<GpuMetrics>,
    gpu_count: usize,
    /// pid -> (adapter index, engine id, engine type, utilization)
    engines_by_pid: HashMap<u32, Vec<(usize, String, Engine, f64)>>,
    /// (pid, adapter index) -> (dedicated MB, shared MB)
    memory_by_pid: HashMap<(u32, usize), (f64, f64)>,
}

impl GpuSnapshot {
    pub fn build(
        adapters: &[Adapter],
        gpu_count: usize,
        engine_values: Vec<(String, f64)>,
        adapter_dedicated: Vec<(String, f64)>,
        adapter_shared: Vec<(String, f64)>,
        process_dedicated: Vec<(String, f64)>,
        process_shared: Vec<(String, f64)>,
    ) -> Self {
        let index_of = |luid: &str| adapters.iter().position(|a| a.luid == luid);
        let mut snap = GpuSnapshot { gpu_count, ..Default::default() };

        let mut all = Vec::new();
        for (name, value) in engine_values {
            let Some((pid, luid, engine_id, engine)) = parse_engine(&name) else { continue };
            let Some(idx) = index_of(&luid) else { continue };
            all.push((idx, engine_id.clone(), engine, value));
            snap.engines_by_pid.entry(pid).or_default().push((idx, engine_id, engine, value));
        }
        snap.adapters = combine(adapters.len(), all.into_iter());

        for (name, value) in adapter_dedicated {
            if let Some(idx) = parse_luid(&name).and_then(|l| index_of(&l)) {
                snap.adapters[idx].dedicated_mb += value / MB;
            }
        }
        for (name, value) in adapter_shared {
            if let Some(idx) = parse_luid(&name).and_then(|l| index_of(&l)) {
                snap.adapters[idx].shared_mb += value / MB;
            }
        }
        for (name, value) in process_dedicated {
            if let (Some(pid), Some(idx)) = (parse_pid(&name), parse_luid(&name).and_then(|l| index_of(&l))) {
                snap.memory_by_pid.entry((pid, idx)).or_default().0 += value / MB;
            }
        }
        for (name, value) in process_shared {
            if let (Some(pid), Some(idx)) = (parse_pid(&name), parse_luid(&name).and_then(|l| index_of(&l))) {
                snap.memory_by_pid.entry((pid, idx)).or_default().1 += value / MB;
            }
        }
        snap
    }

    /// Combined GPU usage of a group of processes, measured the way Task
    /// Manager does: engine loads are summed across the processes, then the
    /// busiest engine of each type gives that type's figure.
    pub fn for_pids(&self, pids: &[u32], adapters: Range<usize>) -> GpuMetrics {
        let n = self.adapters.len();
        let engines = pids
            .iter()
            .filter_map(|pid| self.engines_by_pid.get(pid))
            .flatten()
            .filter(|(idx, ..)| adapters.contains(idx))
            .cloned();
        let per_adapter = combine(n, engines);
        let mut m = GpuMetrics::default();
        for a in per_adapter {
            m.util = m.util.max(a.util);
            m.d3 = m.d3.max(a.d3);
            m.compute = m.compute.max(a.compute);
            m.decode = m.decode.max(a.decode);
            m.encode = m.encode.max(a.encode);
            m.copy = m.copy.max(a.copy);
        }
        for pid in pids {
            for idx in adapters.clone() {
                if let Some((d, s)) = self.memory_by_pid.get(&(*pid, idx)) {
                    m.dedicated_mb += d;
                    m.shared_mb += s;
                }
            }
        }
        m
    }

    pub fn gpus(&self) -> Range<usize> {
        0..self.gpu_count
    }

    pub fn npus(&self) -> Range<usize> {
        self.gpu_count..self.adapters.len()
    }

    pub fn pid_util(&self, pid: u32, adapters: Range<usize>) -> f64 {
        let Some(engines) = self.engines_by_pid.get(&pid) else { return 0.0 };
        let engines = engines.iter().filter(|(idx, ..)| adapters.contains(idx)).cloned();
        combine(self.adapters.len(), engines).iter().fold(0.0, |acc, a| acc.max(a.util))
    }

    pub fn pid_memory(&self, pid: u32, adapters: Range<usize>) -> f64 {
        adapters
            .filter_map(|idx| self.memory_by_pid.get(&(pid, idx)))
            .map(|(d, s)| d + s)
            .sum()
    }
}

/// Sums engine loads per engine, then takes the busiest engine per type.
fn combine(
    adapter_count: usize,
    engines: impl Iterator<Item = (usize, String, Engine, f64)>,
) -> Vec<GpuMetrics> {
    let mut per_engine: HashMap<(usize, String), (Engine, f64)> = HashMap::new();
    for (idx, id, engine, value) in engines {
        per_engine.entry((idx, id)).or_insert((engine, 0.0)).1 += value;
    }
    let mut out = vec![GpuMetrics::default(); adapter_count];
    for ((idx, _), (engine, value)) in per_engine {
        let value = value.clamp(0.0, 100.0);
        let m = &mut out[idx];
        m.util = m.util.max(value);
        let slot = match engine {
            Engine::D3 => &mut m.d3,
            Engine::Compute => &mut m.compute,
            Engine::Decode => &mut m.decode,
            Engine::Encode => &mut m.encode,
            Engine::Copy => &mut m.copy,
            Engine::Other => continue,
        };
        *slot = slot.max(value);
    }
    out
}

/// Parses `pid_1234_luid_0x00000000_0x0000D1B6_phys_0_eng_3_engtype_VideoDecode`.
fn parse_engine(name: &str) -> Option<(u32, String, String, Engine)> {
    let lower = name.to_ascii_lowercase();
    let pid = parse_pid(&lower)?;
    let luid = parse_luid(&lower)?;
    let phys = field(&lower, "_phys_")?;
    let eng = field(&lower, "_eng_")?;
    let engtype = &lower[lower.find("_engtype_")? + "_engtype_".len()..];
    let engine = if engtype == "3d" {
        Engine::D3
    } else if engtype.starts_with("compute") {
        Engine::Compute
    } else if engtype.starts_with("videodecode") {
        Engine::Decode
    } else if engtype.starts_with("videoencode") {
        Engine::Encode
    } else if engtype.starts_with("copy") {
        Engine::Copy
    } else {
        Engine::Other
    };
    Some((pid, luid, format!("{phys}_{eng}"), engine))
}

fn parse_pid(name: &str) -> Option<u32> {
    field(&name.to_ascii_lowercase(), "pid_")?.parse().ok()
}

fn parse_luid(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let start = lower.find("luid_")? + "luid_".len();
    lower.get(start..start + 21).map(str::to_string)
}

/// Returns the text after `key` up to the next underscore.
fn field<'a>(name: &'a str, key: &str) -> Option<&'a str> {
    let start = name.find(key)? + key.len();
    let rest = &name[start..];
    Some(rest.split('_').next().unwrap_or(rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_engine_instance() {
        let (pid, luid, id, engine) =
            parse_engine("pid_1234_luid_0x00000000_0x0000D1B6_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!(pid, 1234);
        assert_eq!(luid, "0x00000000_0x0000d1b6");
        assert_eq!(id, "0_3");
        assert!(engine == Engine::Decode);
    }

    #[test]
    fn sums_per_engine_then_takes_max() {
        let adapters = vec![Adapter {
            name: "GPU".into(),
            luid: "0x00000000_0x0000d1b6".into(),
            dedicated_total_mb: 0.0,
            shared_total_mb: 0.0,
        }];
        let engines = vec![
            ("pid_1_luid_0x00000000_0x0000D1B6_phys_0_eng_0_engtype_3D".into(), 20.0),
            ("pid_2_luid_0x00000000_0x0000D1B6_phys_0_eng_0_engtype_3D".into(), 30.0),
            ("pid_2_luid_0x00000000_0x0000D1B6_phys_0_eng_1_engtype_Compute_0".into(), 40.0),
        ];
        let mem = vec![("pid_2_luid_0x00000000_0x0000D1B6_phys_0".into(), 2.0 * MB)];
        let snap = GpuSnapshot::build(&adapters, 1, engines, vec![], vec![], mem, vec![]);
        assert_eq!(snap.adapters[0].d3, 50.0);
        assert_eq!(snap.adapters[0].util, 50.0);
        let p = snap.for_pids(&[2], snap.gpus());
        assert_eq!(p.util, 40.0);
        assert_eq!(p.d3, 30.0);
        assert_eq!(p.dedicated_mb, 2.0);
    }

    #[test]
    fn keeps_npu_separate_from_gpu() {
        let adapter = |luid: &str| Adapter {
            name: "x".into(),
            luid: luid.into(),
            dedicated_total_mb: 0.0,
            shared_total_mb: 0.0,
        };
        let adapters = vec![adapter("0x00000000_0x000101ff"), adapter("0x00000000_0x0001068a")];
        let engines = vec![
            ("pid_7_luid_0x00000000_0x000101FF_phys_0_eng_0_engtype_3D".into(), 10.0),
            ("pid_7_luid_0x00000000_0x0001068A_phys_0_eng_0_engtype_Neural".into(), 60.0),
        ];
        let mem = vec![("pid_7_luid_0x00000000_0x0001068A_phys_0".into(), 3.0 * MB)];
        let snap = GpuSnapshot::build(&adapters, 1, engines, vec![], vec![], vec![], mem);
        assert_eq!(snap.adapters[1].util, 60.0);
        assert_eq!(snap.for_pids(&[7], snap.gpus()).util, 10.0);
        let npu = snap.for_pids(&[7], snap.npus());
        assert_eq!((npu.util, npu.shared_mb), (60.0, 3.0));
        assert_eq!(snap.pid_memory(7, snap.gpus()), 0.0);
    }
}
