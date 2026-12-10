fn main() {
    esp_idf_hal::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    if let Err(error) = borax_esp::run() {
        log::error!("node stopped: {error}");
    }
}
