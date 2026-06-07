#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, Waker};

use defmt::{info, warn};
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::main;
use esp_hal::time::{Duration, Instant};
use esp_hal::timer::timg::TimerGroup;
use esp_println as _;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{Config as WifiConfig, ControllerConfig, Interface};
use smoltcp::iface::{Config as NetConfig, Interface as NetInterface, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dhcpv4, tcp};
use smoltcp::time::{Duration as SmolDuration, Instant as SmolInstant};
use smoltcp::wire::{EthernetAddress, HardwareAddress};

extern crate alloc;

const WIFI_SSID: &str = "UPC7DBB4EE";
const WIFI_PASSWORD: &str = "0jA0LFEN4fHI";
const HTTP_PORT: u16 = 80;
const CONTROL_GPIO: &str = "GPIO2";
const WIFI_MTU: usize = 1492;

const HTML_ON: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>ESP32-C6 GPIO</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,420px);padding:28px;border:1px solid #324456;background:#172330}h1{font-size:24px;margin:0 0 8px}p{color:#b8c4d0}.state{font-size:36px;color:#63d471;margin:18px 0}.row{display:flex;gap:12px}a{flex:1;text-align:center;padding:16px;border-radius:6px;text-decoration:none;font-weight:700;color:#101820;background:#f4c542}.off{background:#ef6f6c}</style></head><body><main class=panel><h1>ESP32-C6 GPIO</h1><p>Pin GPIO2</p><div class=state>ON</div><div class=row><a href=/on>ON</a><a class=off href=/off>OFF</a></div></main></body></html>"#;

const HTML_OFF: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>ESP32-C6 GPIO</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,420px);padding:28px;border:1px solid #324456;background:#172330}h1{font-size:24px;margin:0 0 8px}p{color:#b8c4d0}.state{font-size:36px;color:#ef6f6c;margin:18px 0}.row{display:flex;gap:12px}a{flex:1;text-align:center;padding:16px;border-radius:6px;text-decoration:none;font-weight:700;color:#101820;background:#f4c542}.off{background:#ef6f6c}</style></head><body><main class=panel><h1>ESP32-C6 GPIO</h1><p>Pin GPIO2</p><div class=state>OFF</div><div class=row><a href=/on>ON</a><a class=off href=/off>OFF</a></div></main></body></html>"#;

esp_bootloader_esp_idf::esp_app_desc!();

struct WifiDevice {
    interface: Interface<'static>,
}

struct WifiRx(esp_radio::wifi::WifiRxToken);
struct WifiTx(esp_radio::wifi::WifiTxToken);

impl Device for WifiDevice {
    type RxToken<'a>
        = WifiRx
    where
        Self: 'a;
    type TxToken<'a>
        = WifiTx
    where
        Self: 'a;

    fn receive(
        &mut self,
        _timestamp: SmolInstant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        self.interface
            .receive()
            .map(|(rx, tx)| (WifiRx(rx), WifiTx(tx)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        self.interface.transmit().map(WifiTx)
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = WIFI_MTU;
        caps.max_burst_size = Some(1);
        caps
    }
}

impl RxToken for WifiRx {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        self.0.consume_token(|buffer| f(buffer))
    }
}

impl TxToken for WifiTx {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        self.0.consume_token(len, f)
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "network socket buffers intentionally live in main"
)]
#[main]
fn main() -> ! {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 65536);
    esp_alloc::heap_allocator!(size: 64 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_interrupt =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_interrupt.software_interrupt0);

    let mut control_pin = Output::new(peripherals.GPIO2, Level::Low, OutputConfig::default());
    let mut gpio_on = false;

    let station_config = StationConfig::default()
        .with_ssid(WIFI_SSID)
        .with_password(WIFI_PASSWORD.into());
    let controller_config =
        ControllerConfig::default().with_initial_config(WifiConfig::Station(station_config));

    let (mut wifi_controller, interfaces) =
        esp_radio::wifi::new(peripherals.WIFI, controller_config)
            .expect("Failed to initialize Wi-Fi");

    info!("Connecting to Wi-Fi '{}'", WIFI_SSID);
    block_on(wifi_controller.connect_async()).expect("Failed to connect to Wi-Fi router");
    info!("Connected to Wi-Fi '{}'", WIFI_SSID);

    let mut device = WifiDevice {
        interface: interfaces.station,
    };
    let mac = EthernetAddress::from_bytes(&device.interface.mac_address());
    let mut net_config = NetConfig::new(HardwareAddress::Ethernet(mac));
    net_config.random_seed = 0x32c6_0001;
    let mut net_interface = NetInterface::new(net_config, &mut device, smoltcp_now());

    let mut socket_storage = [SocketStorage::EMPTY, SocketStorage::EMPTY];
    let mut sockets = SocketSet::new(&mut socket_storage[..]);

    let dhcp_handle = sockets.add(dhcpv4::Socket::new());

    let mut tcp_rx_storage = [0u8; 1024];
    let mut tcp_tx_storage = [0u8; 2048];
    let tcp_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut tcp_rx_storage[..]),
        tcp::SocketBuffer::new(&mut tcp_tx_storage[..]),
    ));

    let mut has_ip = false;
    let mut last_tcp_state = tcp::State::Closed;
    info!("Waiting for an IP address from the router...");

    loop {
        if !wifi_controller.is_connected() {
            info!("Wi-Fi disconnected, reconnecting...");
            has_ip = false;
            net_interface.update_ip_addrs(|addresses| addresses.clear());
            net_interface.routes_mut().remove_default_ipv4_route();
            sockets.get_mut::<dhcpv4::Socket>(dhcp_handle).reset();
            sockets.get_mut::<tcp::Socket>(tcp_handle).abort();
            last_tcp_state = tcp::State::Closed;

            block_on(wifi_controller.connect_async()).expect("Failed to reconnect to Wi-Fi router");
            info!("Wi-Fi reconnected");
        }

        net_interface.poll(smoltcp_now(), &mut device, &mut sockets);

        handle_dhcp(&mut net_interface, &mut sockets, dhcp_handle, &mut has_ip);

        if has_ip {
            handle_http(
                &mut sockets,
                tcp_handle,
                &mut control_pin,
                &mut gpio_on,
                &mut last_tcp_state,
            );
        }

        wait_millis(5);
    }
}

fn handle_dhcp(
    net_interface: &mut NetInterface,
    sockets: &mut SocketSet<'_>,
    dhcp_handle: smoltcp::iface::SocketHandle,
    has_ip: &mut bool,
) {
    let event = sockets.get_mut::<dhcpv4::Socket>(dhcp_handle).poll();

    match event {
        Some(dhcpv4::Event::Configured(config)) => {
            net_interface.update_ip_addrs(|addresses| {
                addresses.clear();
                addresses.push(config.address.into()).ok();
            });

            if let Some(router) = config.router {
                net_interface
                    .routes_mut()
                    .add_default_ipv4_route(router)
                    .ok();
            } else {
                net_interface.routes_mut().remove_default_ipv4_route();
            }

            info!("ESP32 IP address: {}", config.address);
            info!("Open http://<IP>/ on a phone connected to '{}'", WIFI_SSID);
            *has_ip = true;
        }
        Some(dhcpv4::Event::Deconfigured) => {
            net_interface.update_ip_addrs(|addresses| addresses.clear());
            net_interface.routes_mut().remove_default_ipv4_route();
            if *has_ip {
                info!("DHCP address lost");
            }
            *has_ip = false;
        }
        None => {}
    }
}

fn handle_http(
    sockets: &mut SocketSet<'_>,
    tcp_handle: smoltcp::iface::SocketHandle,
    control_pin: &mut Output<'_>,
    gpio_on: &mut bool,
    last_tcp_state: &mut tcp::State,
) {
    let socket = sockets.get_mut::<tcp::Socket>(tcp_handle);

    if socket.state() != *last_tcp_state {
        info!("HTTP TCP state: {:?}", socket.state());
        *last_tcp_state = socket.state();
    }

    if !socket.is_open() {
        match socket.listen(HTTP_PORT) {
            Ok(()) => {
                socket.set_timeout(Some(SmolDuration::from_secs(10)));
                socket.set_ack_delay(None);
                info!("HTTP server listening at http://0.0.0.0:{}/", HTTP_PORT);
            }
            Err(_) => warn!("Failed to listen on TCP port {}", HTTP_PORT),
        }
        return;
    }

    if socket.can_recv() {
        let mut request = [0u8; 256];
        let length = socket.recv_slice(&mut request).unwrap_or(0);

        if request[..length].starts_with(b"GET /on ") {
            control_pin.set_high();
            *gpio_on = true;
            info!("{} ON", CONTROL_GPIO);
        } else if request[..length].starts_with(b"GET /off ") {
            control_pin.set_low();
            *gpio_on = false;
            info!("{} OFF", CONTROL_GPIO);
        }

        let page = if *gpio_on { HTML_ON } else { HTML_OFF };
        if socket.can_send() {
            match socket.send_slice(page) {
                Ok(sent) if sent == page.len() => {
                    info!("HTTP response queued: {} bytes", sent);
                }
                Ok(sent) => {
                    warn!("HTTP response only partially queued: {} bytes", sent);
                }
                Err(_) => warn!("Failed to queue HTTP response"),
            }
        }
        socket.close();
    } else if socket.state() == tcp::State::CloseWait {
        socket.close();
    }
}

fn smoltcp_now() -> SmolInstant {
    SmolInstant::from_millis(Instant::now().duration_since_epoch().as_millis() as i64)
}

fn wait_millis(milliseconds: u64) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(milliseconds) {}
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = pin!(future);

    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => wait_millis(5),
        }
    }
}
