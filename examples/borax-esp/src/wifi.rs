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

type Station = AsyncWifi<EspWifi<'static>>;

/// Configures and starts the station before clock synchronisation joins Wi-Fi.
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
    Ok(wifi)
}

async fn ensure_online(wifi: &mut Station) -> std::net::Ipv4Addr {
    let mut delay = 1;
    loop {
        let attempt = async {
            if !wifi.is_connected()? {
                wifi.connect().await?;
            }
            if !wifi.is_up()? {
                wifi.wait_netif_up().await?;
            }
            wifi.wifi().sta_netif().get_ip_info()
        };
        match attempt.await {
            Ok(info) => return info.ip,
            Err(error) => log::warn!("Wi-Fi unavailable: {error}; retrying in {delay}s"),
        }
        Timer::after(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(60);
    }
}

/// Rejoin after link loss and signal when the advertised address needs rebuilding.
pub async fn monitor(
    wifi: &mut Station,
    mut sntp: EspSntp<'static>,
    address: std::net::Ipv4Addr,
) -> Result<(), Error> {
    use std::time::{Duration, Instant};

    let mut last_sync_or_restart = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let online = wifi.is_up().unwrap_or_else(|error| {
            log::warn!("cannot read Wi-Fi status: {error}");
            false
        });
        if !online {
            log::warn!("Wi-Fi lost; reconnecting");
        }
        let current = ensure_online(wifi).await;
        if current != address {
            log::warn!("address changed to {current}; restarting node");
            return Ok(());
        }
        if sntp.get_sync_status() == SyncStatus::Completed {
            last_sync_or_restart = Instant::now();
        }
        // ESP-IDF polls hourly. Restart after two missed updates or a reconnect.
        if !online || last_sync_or_restart.elapsed() >= Duration::from_secs(7200) {
            log::warn!("restarting clock synchronisation");
            drop(sntp);
            sntp = EspSntp::new_default().map_err(Error::Esp)?;
            last_sync_or_restart = Instant::now();
        }
    }
}

/// Sets the system clock from the network.
///
/// The node cannot run without this: slots are derived from wall-clock
/// time, and a microcontroller starts at 1970. Returns the SNTP service,
/// which must be kept alive to keep the clock disciplined.
pub async fn sync_clock(
    wifi: &mut Station,
) -> Result<(std::net::Ipv4Addr, EspSntp<'static>), Error> {
    let mut address = ensure_online(wifi).await;
    log::info!("wifi connected, address {address}");
    let sntp = EspSntp::new_default().map_err(Error::Esp)?;
    let mut tick = 0;
    loop {
        if sntp.get_sync_status() == SyncStatus::Completed {
            log::info!("clock set from the network");
            return Ok((ensure_online(wifi).await, sntp));
        }
        tick += 1;
        if tick == 100 {
            tick = 0;
            log::warn!("still waiting for the time server");
            address = ensure_online(wifi).await;
            // The system service has had ten seconds. Ask directly, which
            // also shows whether plain UDP sockets work at all.
            match query_time_server() {
                Ok(seconds) => {
                    set_clock(seconds)?;
                    log::info!("clock set by a direct query, {seconds} s since 1970");
                    return Ok((address, sntp));
                }
                Err(error) => log::warn!("direct time query failed: {error}"),
            }
        }
        Timer::after(Duration::from_millis(100)).await;
    }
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
