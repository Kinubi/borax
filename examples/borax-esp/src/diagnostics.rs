use core::fmt;

use esp_idf_hal::sys::nvs_stats_t;
use esp_idf_svc::sys;

#[repr(u32)]
#[derive(Clone, Copy, Debug)]
pub enum HeapType {
    Internal = sys::MALLOC_CAP_INTERNAL,
    External = sys::MALLOC_CAP_SPIRAM,
}

#[derive(Copy, Clone, Debug)]
pub struct HeapStats {
    pub free_heap: usize,
    pub minimum_free_heap: usize,
    pub largest_free_block: usize,
    pub heap_type: HeapType,
}

impl fmt::Display for HeapStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let region = match self.heap_type {
            HeapType::Internal => "Internal RAM",
            HeapType::External => "PSRAM",
        };
        write!(
            f,
            "{region}: free={} KiB min={} KiB largest={} KiB",
            self.free_heap / 1024,
            self.minimum_free_heap / 1024,
            self.largest_free_block / 1024
        )
    }
}

impl HeapStats {
    pub fn capture(heap_type: HeapType) -> Self {
        let caps = heap_type as u32;
        // SAFETY: Reading heap statistics has no preconditions.
        unsafe {
            Self {
                free_heap: sys::heap_caps_get_free_size(caps),
                minimum_free_heap: sys::heap_caps_get_minimum_free_size(caps),
                largest_free_block: sys::heap_caps_get_largest_free_block(caps),
                heap_type,
            }
        }
    }

    pub fn refresh(&mut self) {
        *self = Self::capture(self.heap_type);
    }
}

#[derive(Copy, Clone, Debug)]
pub struct NvsStats {
    pub used_entries: usize,
    pub total_entries: usize,
}

impl NvsStats {
    pub fn capture() -> Result<Self, sys::EspError> {
        let mut nvs_stats = nvs_stats_t::default();
        // SAFETY: A null partition name selects the default NVS partition,
        // and nvs_stats is a valid, writable output parameter.
        let result = unsafe { sys::nvs_get_stats(core::ptr::null(), &mut nvs_stats) };
        sys::esp!(result)?;
        Ok(Self {
            used_entries: nvs_stats.used_entries,
            total_entries: nvs_stats.total_entries,
        })
    }
}

#[derive(Copy, Clone, Debug)]
pub struct Diagnostics {
    pub internal_heap_stats: HeapStats,
    pub external_heap_stats: HeapStats,
    pub stack_high_water_mark: usize,
    pub wifi_rssi: Option<i32>,
    pub nvs_stats: Option<NvsStats>,
}

impl fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.internal_heap_stats)?;
        writeln!(f, "{}", self.external_heap_stats)?;
        writeln!(
            f,
            "Stack: minimum remaining={} KiB",
            self.stack_high_water_mark / 1024
        )?;
        match self.wifi_rssi {
            Some(rssi) => writeln!(f, "Wi-Fi: RSSI={rssi} dBm")?,
            None => writeln!(f, "Wi-Fi: RSSI=N/A")?,
        }
        match self.nvs_stats {
            Some(stats) => write!(
                f,
                "NVS: {}/{} entries",
                stats.used_entries, stats.total_entries
            ),
            None => write!(f, "NVS: N/A"),
        }
    }
}

impl Diagnostics {
    /// Samples the current task's stack and device resources independently.
    pub fn capture() -> Self {
        Self {
            internal_heap_stats: HeapStats::capture(HeapType::Internal),
            external_heap_stats: HeapStats::capture(HeapType::External),
            stack_high_water_mark: Self::capture_stack_high_water_mark(),
            wifi_rssi: Self::capture_wifi_rssi().unwrap_or_else(|error| {
                log::warn!("failed to capture Wi-Fi RSSI: {error}");
                None
            }),
            nvs_stats: NvsStats::capture()
                .inspect_err(|error| log::warn!("failed to capture NVS statistics: {error}"))
                .ok(),
        }
    }

    fn capture_stack_high_water_mark() -> usize {
        // SAFETY: A null handle selects the currently executing task.
        unsafe { sys::uxTaskGetStackHighWaterMark(core::ptr::null_mut()) as usize }
    }

    fn capture_wifi_rssi() -> Result<Option<i32>, sys::EspError> {
        let mut rssi = 0;
        // SAFETY: rssi is a valid, writable output parameter.
        let result = unsafe { sys::esp_wifi_sta_get_rssi(&mut rssi) };
        if result == sys::ESP_ERR_WIFI_NOT_CONNECT as i32 {
            return Ok(None);
        }
        sys::esp!(result)?;
        Ok(Some(rssi))
    }

    pub fn refresh(&mut self) {
        *self = Self::capture();
    }
}
