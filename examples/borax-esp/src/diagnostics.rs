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

#[derive(Default, Copy, Clone, Debug)]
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

    pub fn refresh(&mut self) -> Result<(), sys::EspError> {
        *self = Self::capture()?;
        Ok(())
    }
}

#[derive(Copy, Clone, Debug)]
pub struct Diagnostics {
    pub internal_heap_stats: HeapStats,
    pub external_heap_stats: HeapStats,
    pub stack_high_water_mark: usize,
    pub wifi_rssi: Option<i32>,
    pub nvs_stats: NvsStats,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self {
            internal_heap_stats: HeapStats::capture(HeapType::Internal),
            external_heap_stats: HeapStats::capture(HeapType::External),
            stack_high_water_mark: 0,
            wifi_rssi: None,
            nvs_stats: NvsStats::default(),
        }
    }

    pub fn capture_stack_high_water_mark(&mut self) {
        // SAFETY: A null handle selects the currently executing task.
        unsafe {
            self.stack_high_water_mark =
                sys::uxTaskGetStackHighWaterMark(core::ptr::null_mut()) as usize
        }
    }

    pub fn capture_wifi_rssi(&mut self) -> Result<(), sys::EspError> {
        self.wifi_rssi = None;
        let mut rssi = 0;
        // SAFETY: rssi is a valid, writable output parameter.
        let result = unsafe { sys::esp_wifi_sta_get_rssi(&mut rssi) };
        if result == sys::ESP_ERR_WIFI_NOT_CONNECT as i32 {
            return Ok(());
        }
        sys::esp!(result)?;
        self.wifi_rssi = Some(rssi);
        Ok(())
    }
}
