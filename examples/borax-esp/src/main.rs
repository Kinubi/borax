fn main() {
    esp_idf_hal::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    // iroh reports every packet it sends at the info level.
    for target in [c"iroh::socket::transports", c"tracing::span"] {
        // SAFETY: the tag is a C string that lives for the whole program.
        unsafe {
            esp_idf_svc::sys::esp_log_level_set(
                target.as_ptr(),
                esp_idf_svc::sys::esp_log_level_t_ESP_LOG_WARN,
            );
        }
    }

    if let Err(error) = borax_esp::run() {
        log::error!("node stopped: {error}");
    }
}
