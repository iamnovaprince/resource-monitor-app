//! Thin wrapper over the Windows Performance Data Helper (PDH) API.
//!
//! Counters are added by their English names (`PdhAddEnglishCounterW`), so
//! they work on every Windows display language.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::System::Performance::*;

const ERROR_SUCCESS: u32 = 0;

pub struct Query {
    handle: PDH_HQUERY,
}

#[derive(Clone, Copy)]
pub struct Counter(PDH_HCOUNTER);

impl Query {
    pub fn new() -> Option<Self> {
        let mut handle = PDH_HQUERY::default();
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut handle) };
        (status == ERROR_SUCCESS).then_some(Self { handle })
    }

    /// Adds a counter such as `\Memory\Committed Bytes`. Returns `None` when the
    /// counter does not exist on this machine.
    pub fn add(&self, path: &str) -> Option<Counter> {
        let mut counter = PDH_HCOUNTER::default();
        let status =
            unsafe { PdhAddEnglishCounterW(self.handle, &HSTRING::from(path), 0, &mut counter) };
        (status == ERROR_SUCCESS).then_some(Counter(counter))
    }

    pub fn collect(&self) {
        unsafe {
            let _ = PdhCollectQueryData(self.handle);
        }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.handle);
        }
    }
}

/// Don't clamp values to 100 (summed GPU engines can exceed it briefly).
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const FORMAT: PDH_FMT = PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100);

impl Counter {
    pub fn value(&self) -> Option<f64> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        let status = unsafe { PdhGetFormattedCounterValue(self.0, FORMAT, None, &mut value) };
        if status != ERROR_SUCCESS || !valid(value.CStatus) {
            return None;
        }
        Some(unsafe { value.Anonymous.doubleValue })
    }

    /// Reads every instance of a wildcard counter such as `\GPU Engine(*)\...`.
    pub fn values(&self) -> Vec<(String, f64)> {
        let mut size = 0u32;
        let mut count = 0u32;
        let status =
            unsafe { PdhGetFormattedCounterArrayW(self.0, FORMAT, &mut size, &mut count, None) };
        if status != PDH_MORE_DATA || size == 0 {
            return Vec::new();
        }
        // u64 storage keeps the item array correctly aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(self.0, FORMAT, &mut size, &mut count, Some(items))
        };
        if status != ERROR_SUCCESS {
            return Vec::new();
        }
        let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
        items
            .iter()
            .filter(|item| valid(item.FmtValue.CStatus))
            .map(|item| {
                let name = unsafe { item.szName.to_string() }.unwrap_or_default();
                (name, unsafe { item.FmtValue.Anonymous.doubleValue })
            })
            .collect()
    }
}

fn valid(cstatus: u32) -> bool {
    cstatus == PDH_CSTATUS_VALID_DATA || cstatus == PDH_CSTATUS_NEW_DATA
}
