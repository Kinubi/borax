//! Getting the device onto the network and giving it the time.

use embassy_time::{Duration, Timer};
use embedded_svc::wifi::{AuthMethod, ClientConfiguration, Configuration};
use esp_idf_hal::modem::Modem;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::{EspSntp, SyncStatus};
use esp_idf_svc::timer::EspTaskTimerService;
use esp_idf_svc::wifi::{AsyncWifi, EspWifi};

use crate::Error;

/// Joins the configured network and waits for an address.
pub async fn connect(
    modem: Modem<'static>,
    sys_loop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    ssid: &str,
    password: &str,
) -> Result<AsyncWifi<EspWifi<'static>>, Error> {
    let timer = EspTaskTimerService::new().map_err(Error::Esp)?;
    let mut wifi = AsyncWifi::wrap(
        EspWifi::new(modem, sys_loop.clone(), Some(nvs)).map_err(Error::Esp)?,
        sys_loop,
        timer,
    )
    .map_err(Error::Esp)?;

    wifi.set_configuration(&Configuration::Client(ClientConfiguration {
        ssid: ssid
            .try_into()
            .map_err(|_| Error::Config("WIFI_SSID is too long"))?,
        password: password
            .try_into()
            .map_err(|_| Error::Config("WIFI_PASS is too long"))?,
        auth_method: AuthMethod::WPA2Personal,
        ..Default::default()
    }))
    .map_err(Error::Esp)?;

    wifi.start().await.map_err(Error::Esp)?;
    wifi.connect().await.map_err(Error::Esp)?;
    wifi.wait_netif_up().await.map_err(Error::Esp)?;

    let ip = wifi.wifi().sta_netif().get_ip_info().map_err(Error::Esp)?;
    log::info!("wifi connected, address {}", ip.ip);
    Ok(wifi)
}

/// Sets the system clock from the network.
///
/// The node cannot run without this: slots are derived from wall-clock
/// time, and a microcontroller starts at 1970. Returns the SNTP service,
/// which must be kept alive to keep the clock disciplined.
pub async fn sync_clock() -> Result<EspSntp<'static>, Error> {
    report_network();
    let sntp = EspSntp::new_default().map_err(Error::Esp)?;
    for tick in 0..600 {
        if sntp.get_sync_status() == SyncStatus::Completed {
            log::info!("clock set from the network");
            return Ok(sntp);
        }
        if tick % 100 == 99 {
            log::warn!("still waiting for the time server");
            report_network();
            // The system service has had ten seconds. Ask directly, which
            // also shows whether plain UDP sockets work at all.
            match query_time_server() {
                Ok(seconds) => {
                    set_clock(seconds)?;
                    log::info!("clock set by a direct query, {seconds} s since 1970");
                    return Ok(sntp);
                }
                Err(error) => log::warn!("direct time query failed: {error}"),
            }
        }
        Timer::after(Duration::from_millis(100)).await;
    }
    Err(Error::Config("no answer from the time server"))
}

/// Logs whether names resolve and how much memory is free, which is what
/// to look at first when the clock or the network does not come up.
fn report_network() {
    use std::net::ToSocketAddrs;

    match ("pool.ntp.org", 123).to_socket_addrs() {
        Ok(mut addresses) => log::info!("pool.ntp.org resolves to {:?}", addresses.next()),
        Err(error) => log::warn!("pool.ntp.org does not resolve: {error}"),
    }
    // SAFETY: reading heap statistics has no preconditions.
    let (internal, external) = unsafe {
        (
            esp_idf_svc::sys::heap_caps_get_free_size(esp_idf_svc::sys::MALLOC_CAP_INTERNAL),
            esp_idf_svc::sys::heap_caps_get_free_size(esp_idf_svc::sys::MALLOC_CAP_SPIRAM),
        )
    };
    log::info!("free memory: {internal} bytes internal, {external} bytes external");
}

/// Sends one SNTP request over an ordinary UDP socket and returns the
/// server's time in seconds since 1970.
fn query_time_server() -> std::io::Result<u64> {
    use std::net::{ToSocketAddrs, UdpSocket};

    /// Seconds between the NTP epoch (1900) and the Unix epoch (1970).
    const NTP_TO_UNIX: u64 = 2_208_988_800;

    let server = ("pool.ntp.org", 123)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("the time server has no address"))?;
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
    let mut request = [0u8; 48];
    request[0] = 0x1b; // version 3, client mode
    socket.send_to(&request, server)?;
    let mut reply = [0u8; 48];
    let (length, _) = socket.recv_from(&mut reply)?;
    if length < 48 {
        return Err(std::io::Error::other("the time server sent a short reply"));
    }
    let seconds = u64::from(u32::from_be_bytes([
        reply[40], reply[41], reply[42], reply[43],
    ]));
    seconds
        .checked_sub(NTP_TO_UNIX)
        .ok_or_else(|| std::io::Error::other("the time server sent a time before 1970"))
}

fn set_clock(seconds: u64) -> Result<(), Error> {
    let time = esp_idf_svc::sys::timeval {
        tv_sec: seconds as _,
        tv_usec: 0,
    };
    // SAFETY: `time` is a valid timeval and the timezone argument may be null.
    let result = unsafe { esp_idf_svc::sys::settimeofday(&time, core::ptr::null()) };
    if result == 0 {
        Ok(())
    } else {
        Err(Error::Config("could not set the system clock"))
    }
}
