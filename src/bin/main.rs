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
use esp_hal::Blocking;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{DriveMode, Level, Output, OutputConfig, Pull};
use esp_hal::main;
use esp_hal::time::{Duration, Instant};
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Parity, RxError, Uart};
use esp_println as _;
use esp_radio::wifi::ap::AccessPointConfig;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{AuthenticationMethod, Config as WifiConfig, ControllerConfig, Interface};
use smoltcp::iface::{Config as NetConfig, Interface as NetInterface, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dhcpv4, tcp, udp};
use smoltcp::time::{Duration as SmolDuration, Instant as SmolInstant};
use smoltcp::wire::{
    EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address, Ipv4Cidr,
};

extern crate alloc;
//############################ FIRST SETUP ############################
// 1. Connect to ESP32C6-STM-SETUP"
// 2. Open http://192.168.4.1/ on your device
// 3. Enter WIFI_SSID and WIFI_PASSWORD
//    ESP32 will try to connect 3 times
// 4. If not connected , goto (1) and try to enter correct credetials
//    else open http://192.168.0.68/

const WIFI_SSID: &str = "YOUR_DEFAULT_SSID";
const WIFI_PASSWORD: &str = "YOUR_DEFAULT_PASS";
const WIFI_CONNECT_ATTEMPTS: usize = 3;
const WIFI_CREDENTIAL_SSID_MAX: usize = 32;
const WIFI_CREDENTIAL_PASSWORD_MAX: usize = 64;
const WIFI_FORM_CAPACITY: usize = 256;
const WIFI_UART_FRAME_MAX: usize = 128;
const WIFI_UART_PREFIX: &[u8] = b"WIFISET:";
const WIFI_UART_CLEAR: &[u8] = b"WIFICLEAR";
const WIFI_UART_STATUS_REQUEST: &[u8] = b"WIFISTATUS?";
const WIFI_UART_SEPARATOR: u8 = b'\t';
const WIFI_UART_ACK: &[u8] = b"WIFIOK\n";
const WIFI_UART_ERR: &[u8] = b"WIFIERR\n";
const WIFI_UART_STATUS_PREFIX: &[u8] = b"WIFISTATUS:";
const WIFI_UART_SETUP_PREFIX: &[u8] = b"WIFISETUP:";
const WIFI_STORE_FLASH_OFFSET: u32 = 0x003F_F000;
const WIFI_STORE_SECTOR_SIZE: u32 = 4096;
const WIFI_STORE_MAGIC: &[u8; 4] = b"WIFI";
const WIFI_STORE_VERSION: u8 = 1;
const WIFI_STORE_RECORD_LEN: usize =
    4 + 1 + 1 + 1 + 1 + WIFI_CREDENTIAL_SSID_MAX + WIFI_CREDENTIAL_PASSWORD_MAX + 4;
const SETUP_AP_SSID: &str = "ESP32C6-STM-SETUP";
const SETUP_AP_PASSWORD: &str = "12345678";
const SETUP_AP_IP: Ipv4Address = Ipv4Address::new(192, 168, 4, 1);
const SETUP_CLIENT_IP: Ipv4Address = Ipv4Address::new(192, 168, 4, 2);
const SETUP_NETMASK: Ipv4Address = Ipv4Address::new(255, 255, 255, 0);
const STATION_FALLBACK_PAGE: &str = "192.168.0.68";
const HTTP_PORT: u16 = 80;
const WIFI_MTU: usize = 1492;
const PROVISION_SUCCESS_HOLD_MS: u64 = 7_000;

const STM_UART_BAUD: u32 = 115_200;
const STM_FLASH_BASE: u32 = 0x0800_0000;
const STM_FLASH_SIZE: usize = 512 * 1024;
const STM_RAM_BASE: u32 = 0x2000_0000;
const STM_RAM_SIZE: u32 = 128 * 1024;
const STM_WRITE_CHUNK: usize = 256;
const STM_BOOTLOADER_MAGIC: &[u8] = b"ESPBOOT!";
const STM_BOOTLOADER_APP_ACK: u8 = 0xA5;
const HTTP_HEADER_CAPACITY: usize = 1024;
const HTTP_RX_CHUNK: usize = 512;
const ACK_TIMEOUT_MS: u64 = 1_000;
const ERASE_TIMEOUT_MS: u64 = 30_000;

const HTTP_INDEX: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html>
<html>
<head>
<meta name=viewport content="width=device-width,initial-scale=1">
<title>ESP32-C6 STM32 Programmer</title>

<style>
body{
    font-family:system-ui,sans-serif;
    margin:0;
    display:grid;
    min-height:100vh;
    place-items:center;
    background:#101820;
    color:#f5f7fa
}

.panel{
    width:min(92vw,460px);
    padding:28px;
    border:1px solid #324456;
    background:#172330
}

h1{
    font-size:23px;
    margin:0 0 14px
}

.meta{
    color:#b8c4d0;
    margin:0 0 20px
}

.row{
    display:grid;
    gap:12px
}

input,button{
    font:inherit
}

input{
    padding:12px;
    background:#101820;
    border:1px solid #496174;
    color:#f5f7fa
}

button{
    padding:15px;
    border:0;
    border-radius:6px;
    background:#f4c542;
    color:#101820;
    font-weight:800;
    cursor:pointer
}

button:disabled{
    opacity:.5;
    cursor:not-allowed
}

.progress{
    display:none;
    margin-top:20px
}

.progress-info{
    display:flex;
    justify-content:space-between;
    margin-bottom:7px;
    color:#b8c4d0;
    font-size:14px
}

.bar{
    width:100%;
    height:16px;
    background:#101820;
    border:1px solid #496174;
    border-radius:8px;
    overflow:hidden
}

.bar-fill{
    width:0%;
    height:100%;
    background:#f4c542
}

.status{
    margin-top:12px;
    color:#b8c4d0;
    min-height:1.4em
}
</style>
</head>

<body>
<main class=panel>

<h1>STM32G474 firmware</h1>

<p class=meta>
Flash raw .bin to 0x08000000 through STM USART1 PA10/PA9 bootloader.
</p>

<div class=row>
<input id=f type=file accept=".bin,application/octet-stream">
<button id=b>Flash STM32</button>
</div>

<div id=p class=progress>

<div class=progress-info>
<span id=bytes>0 / 0 bytes</span>
<span id=percent>0%</span>
</div>

<div class=bar>
<div id=fill class=bar-fill></div>
</div>

</div>

<div id=s class=status></div>

</main>

<script>
const f=document.getElementById('f');
const b=document.getElementById('b');
const s=document.getElementById('s');
const p=document.getElementById('p');
const fill=document.getElementById('fill');
const percent=document.getElementById('percent');
const bytes=document.getElementById('bytes');

let shown=0;
let target=0;
let animating=false;

function animateProgress(){
    if(!animating)return;

    const diff=target-shown;

    if(Math.abs(diff)>0.02){
        shown+=diff*0.08;

        fill.style.width=shown+'%';
        percent.textContent=Math.floor(shown)+'%';
    }else{
        shown=target;

        fill.style.width=shown+'%';
        percent.textContent=Math.floor(shown)+'%';
    }

    requestAnimationFrame(animateProgress);
}

b.onclick=()=>{

    if(!f.files.length){
        s.textContent='Choose a .bin file';
        return;
    }

    const file=f.files[0];

    b.disabled=true;
    f.disabled=true;

    p.style.display='block';

    shown=0;
    target=0;
    animating=true;

    fill.style.width='0%';
    percent.textContent='0%';

    bytes.textContent='0 / '+file.size+' bytes';
    s.textContent='Uploading firmware...';

    requestAnimationFrame(animateProgress);

    const x=new XMLHttpRequest();

    x.open('POST','/flash');

    x.setRequestHeader(
        'Content-Type',
        'application/octet-stream'
    );

    x.upload.onprogress=e=>{

        if(!e.lengthComputable)return;

        target=Math.min(
            99,
            e.loaded*100/e.total
        );

        bytes.textContent=
            e.loaded+' / '+e.total+' bytes';

        s.textContent='Programming STM32...';
    };

    x.onload=()=>{

        if(x.status>=200&&x.status<300){

            target=100;

            setTimeout(()=>{
                shown=100;
                fill.style.width='100%';
                percent.textContent='100%';
                bytes.textContent=file.size+' / '+file.size+' bytes';

                animating=false;

                s.textContent='STM Programmed';
                b.disabled=false;
                f.disabled=false;

            },300);

        }else{

            animating=false;

            s.textContent='Programming failed';

            b.disabled=false;
            f.disabled=false;
        }
    };

    x.onerror=()=>{

        animating=false;

        s.textContent='Upload failed';

        b.disabled=false;
        f.disabled=false;
    };

    x.send(file);
};
</script>

</body>
</html>"#;


const HTTP_FLASH_OK: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>Flash complete</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,430px);padding:28px;border:1px solid #324456;background:#172330}h1{font-size:24px;margin:0 0 10px}.ok{color:#63d471;font-size:34px;font-weight:800}a{color:#f4c542}</style></head><body><main class=panel><div class=ok>OK</div><h1>STM32 programmed</h1><p>The board was reset after programming.</p><a href="/">Back</a></main></body></html>"#;

const HTTP_FLASH_ERROR: &[u8] = br#"HTTP/1.0 500 Internal Server Error
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>Flash failed</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,430px);padding:28px;border:1px solid #324456;background:#172330}.bad{color:#ef6f6c;font-size:34px;font-weight:800}a{color:#f4c542}</style></head><body><main class=panel><div class=bad>FAILED</div><h1>STM32 programming failed</h1><p>Check wiring and serial monitor log.</p><a href="/">Back</a></main></body></html>"#;

const HTTP_BAD_REQUEST: &[u8] = br#"HTTP/1.0 400 Bad Request
Content-Type: text/plain; charset=utf-8
Cache-Control: no-store
Connection: close

Bad request
"#;

const HTTP_TOO_LARGE: &[u8] = br#"HTTP/1.0 413 Payload Too Large
Content-Type: text/plain; charset=utf-8
Cache-Control: no-store
Connection: close

Firmware is too large for STM32G474RE flash
"#;

const HTTP_PROVISION_INDEX: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>ESP32-C6 Wi-Fi setup</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,460px);padding:28px;border:1px solid #324456;background:#172330}h1{font-size:23px;margin:0 0 14px}.meta{color:#b8c4d0;margin:0 0 20px}.row{display:grid;gap:12px}input,button{font:inherit}input{padding:12px;background:#101820;border:1px solid #496174;color:#f5f7fa}button{padding:15px;border:0;border-radius:6px;background:#f4c542;color:#101820;font-weight:800}.show{display:flex;gap:8px;align-items:center;color:#b8c4d0}.show input{width:auto}.status{margin-top:16px;color:#b8c4d0;min-height:1.4em}code{color:#f4c542}</style></head><body><main class=panel><h1>ESP32-C6 Wi-Fi setup</h1><p class=meta>Connect this module to your router. Setup AP: <code>ESP32C6-STM-SETUP</code>, password <code>12345678</code>, page <code>http://192.168.4.1/</code>.</p><form class=row method=post action=/wifi><input name=ssid maxlength=32 placeholder="Wi-Fi SSID" required autofocus><input id=p name=password maxlength=64 placeholder="Wi-Fi password" type=password><label class=show><input id=show type=checkbox>Show password</label><button>Save and connect</button></form><div id=s class=status></div></main><script>const p=document.getElementById('p'),show=document.getElementById('show'),s=document.getElementById('s');show.onchange=()=>p.type=show.checked?'text':'password';setInterval(async()=>{try{const r=await fetch('/wifi/status');const t=(await r.text()).trim();s.textContent=t==='SUCCESS'?'Connection SUCCESS':t==='FAIL'?'Connection FAIL':t==='CONNECTING'?'Connecting...':''}catch(e){}},1000)</script></body></html>"#;

const HTTP_WIFI_CONNECTING: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>Wi-Fi connecting</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,430px);padding:28px;border:1px solid #324456;background:#172330}.wait{color:#f4c542;font-size:34px;font-weight:800}code{color:#f4c542}</style></head><body><main class=panel><div class=wait>...</div><h1>Connecting to Wi-Fi</h1><p id=s>Checking credentials. Keep this page open.</p></main><script>async function poll(){try{const r=await fetch('/wifi/status');const t=(await r.text()).trim();document.getElementById('s').textContent=t;if(t==='SUCCESS')location='/wifi/success';else if(t==='FAIL')location='/wifi/fail';}catch(e){document.getElementById('s').textContent='Waiting for ESP32-C6...';}setTimeout(poll,1000)}poll()</script></body></html>"#;

const HTTP_WIFI_SUCCESS: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>Connection SUCCESS</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,430px);padding:28px;border:1px solid #324456;background:#172330}.ok{color:#63d471;font-size:34px;font-weight:800}a,code{color:#f4c542}</style></head><body><main class=panel><div class=ok>SUCCESS</div><h1>Connection SUCCESS</h1><p>ESP32-C6 joined the router. Reconnect this phone or PC to the same Wi-Fi network and open <a href="http://192.168.0.68/">http://192.168.0.68/</a>.</p><p>Use <code>http://</code>, not <code>https://</code>.</p></main></body></html>"#;

const HTTP_WIFI_FAIL: &[u8] = br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Cache-Control: no-store
Connection: close

<!doctype html><html><head><meta name=viewport content="width=device-width,initial-scale=1"><title>Connection FAIL</title><style>body{font-family:system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#101820;color:#f5f7fa}.panel{width:min(92vw,460px);padding:28px;border:1px solid #324456;background:#172330}.bad{color:#ef6f6c;font-size:34px;font-weight:800}.row{display:grid;gap:12px}input,button{font:inherit}input{padding:12px;background:#101820;border:1px solid #496174;color:#f5f7fa}button{padding:15px;border:0;border-radius:6px;background:#f4c542;color:#101820;font-weight:800}.show{display:flex;gap:8px;align-items:center;color:#b8c4d0}.show input{width:auto}</style></head><body><main class=panel><div class=bad>FAIL</div><h1>Connection FAIL</h1><p>SSID or password was rejected. Try again without reconnecting to the setup AP.</p><form class=row method=post action=/wifi><input name=ssid maxlength=32 placeholder="Wi-Fi SSID" required autofocus><input id=p name=password maxlength=64 placeholder="Wi-Fi password" type=password><label class=show><input id=show type=checkbox>Show password</label><button>Try again</button></form></main><script>const p=document.getElementById('p'),s=document.getElementById('show');s.onchange=()=>p.type=s.checked?'text':'password'</script></body></html>"#;

const HTTP_WIFI_STATUS_IDLE: &[u8] = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nIDLE\n";
const HTTP_WIFI_STATUS_CONNECTING: &[u8] = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nCONNECTING\n";
const HTTP_WIFI_STATUS_SUCCESS: &[u8] = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nSUCCESS\n";
const HTTP_WIFI_STATUS_FAIL: &[u8] = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nFAIL\n";

esp_bootloader_esp_idf::esp_app_desc!();

struct WifiDevice {
    interface: Interface<'static>,
}

struct WifiRx(esp_radio::wifi::WifiRxToken);
struct WifiTx(esp_radio::wifi::WifiTxToken);

#[derive(Clone, Copy, PartialEq, Eq)]
struct WifiCredentials {
    ssid: [u8; WIFI_CREDENTIAL_SSID_MAX],
    ssid_len: usize,
    password: [u8; WIFI_CREDENTIAL_PASSWORD_MAX],
    password_len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, defmt::Format)]
enum NetworkMode {
    Station,
    Provisioning,
}

#[derive(Clone, Copy, PartialEq, Eq, defmt::Format)]
enum ProvisionStatus {
    Idle,
    Connecting,
    Success,
    Fail,
}

#[derive(Clone, Copy)]
enum WifiAction {
    Credentials(WifiCredentials),
    ClearCredentials,
}

#[derive(Clone, Copy)]
enum HttpResponse {
    Index,
    ProvisionIndex,
    WifiConnecting,
    WifiSuccess,
    WifiFail,
    WifiStatusIdle,
    WifiStatusConnecting,
    WifiStatusSuccess,
    WifiStatusFail,
    FlashOk,
    FlashError,
    BadRequest,
    TooLarge,
}

#[derive(Clone, Copy)]
struct UploadProgress {
    total: usize,
    remaining: usize,
    address: u32,
    buffered: usize,
    started: bool,
}

enum HttpMode {
    Header { length: usize },
    Upload(UploadProgress),
    WifiForm { length: usize, remaining: usize },
}

struct HttpSession {
    mode: HttpMode,
    header: [u8; HTTP_HEADER_CAPACITY],
    flash_buffer: [u8; STM_WRITE_CHUNK],
    wifi_form: [u8; WIFI_FORM_CAPACITY],
    response: Option<HttpResponse>,
    response_offset: usize,
}

struct SetupDhcpServer {
    request: [u8; 576],
    response: [u8; 576],
}

struct WifiUartReceiver {
    buffer: [u8; WIFI_UART_FRAME_MAX],
    length: usize,
}

struct UploadFeedResult {
    consumed: usize,
    response: Option<HttpResponse>,
}

#[repr(align(4))]
struct AlignedWifiRecord([u8; WIFI_STORE_RECORD_LEN]);

unsafe extern "C" {
    fn esp_rom_spiflash_read(src_addr: u32, data: *mut u32, len: u32) -> i32;
    fn esp_rom_spiflash_write(dest_addr: u32, data: *const u32, len: u32) -> i32;
    fn esp_rom_spiflash_erase_sector(sector_number: u32) -> i32;
    fn esp_rom_spiflash_unlock() -> i32;
}

impl HttpSession {
    #[allow(
        clippy::large_stack_frames,
        reason = "HTTP parser owns fixed buffers for the whole connection"
    )]
    fn new() -> Self {
        Self {
            mode: HttpMode::Header { length: 0 },
            header: [0; HTTP_HEADER_CAPACITY],
            flash_buffer: [0xFF; STM_WRITE_CHUNK],
            wifi_form: [0; WIFI_FORM_CAPACITY],
            response: None,
            response_offset: 0,
        }
    }

    fn reset(&mut self) {
        self.mode = HttpMode::Header { length: 0 };
        self.flash_buffer.fill(0xFF);
        self.wifi_form.fill(0);
        self.response = None;
        self.response_offset = 0;
    }
}

impl SetupDhcpServer {
    #[allow(
        clippy::large_stack_frames,
        reason = "DHCP parser owns fixed request/response buffers for the setup loop"
    )]
    fn new() -> Self {
        Self {
            request: [0; 576],
            response: [0; 576],
        }
    }
}

impl WifiUartReceiver {
    fn new() -> Self {
        Self {
            buffer: [0; WIFI_UART_FRAME_MAX],
            length: 0,
        }
    }

    fn reset(&mut self) {
        self.length = 0;
    }
}

impl WifiCredentials {
    fn from_strs(ssid: &str, password: &str) -> Option<Self> {
        if ssid.is_empty()
            || ssid.len() > WIFI_CREDENTIAL_SSID_MAX
            || password.len() > WIFI_CREDENTIAL_PASSWORD_MAX
        {
            return None;
        }

        let mut credentials = Self {
            ssid: [0; WIFI_CREDENTIAL_SSID_MAX],
            ssid_len: ssid.len(),
            password: [0; WIFI_CREDENTIAL_PASSWORD_MAX],
            password_len: password.len(),
        };

        credentials.ssid[..ssid.len()].copy_from_slice(ssid.as_bytes());
        credentials.password[..password.len()].copy_from_slice(password.as_bytes());
        Some(credentials)
    }

    fn ssid(&self) -> &str {
        core::str::from_utf8(&self.ssid[..self.ssid_len]).unwrap_or("")
    }

    fn password(&self) -> &str {
        core::str::from_utf8(&self.password[..self.password_len]).unwrap_or("")
    }
}

#[derive(Clone, Copy, defmt::Format)]
enum FlashError {
    BadVector,
    EmptyFirmware,
    EraseFailed,
    Nack,
    Timeout,
    TooLarge,
    UnexpectedReply,
    Uart,
    UartRx(RxError),
    VerifyFailed,
}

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
    let mut stm_nrst = Output::new(
        peripherals.GPIO1,
        Level::High,
        OutputConfig::default().with_drive_mode(DriveMode::OpenDrain),
    );
    // let mut stm_boot0 = Output::new(
    //     peripherals.GPIO2,
    //     Level::Low,
    //     OutputConfig::default()
    //         .with_drive_mode(DriveMode::OpenDrain)
    //         .with_pull(Pull::Down),
    // );
    let mut stm_boot0 = Output::new(
        peripherals.GPIO2,
        Level::Low,
        OutputConfig::default(),
    );
    wait_millis(50);
    let mut stm_uart = Uart::new(
        peripherals.UART1,
        UartConfig::default()
            .with_baudrate(STM_UART_BAUD)
            .with_parity(Parity::Even),
    )
    .expect("Failed to initialize STM32 UART")
    // ESP32-C6 board pins labeled TX/RX are GPIO16/GPIO17.
    // Connect them to a STM32 ROM-bootloader UART, for example PA10/PA9 for USART1.
    .with_tx(peripherals.GPIO16)
    .with_rx(peripherals.GPIO17);

    let controller_config = ControllerConfig::default();
    let (mut wifi_controller, interfaces) =
        esp_radio::wifi::new(peripherals.WIFI, controller_config)
            .expect("Failed to initialize Wi-Fi");

    let mut station_device = WifiDevice {
        interface: interfaces.station,
    };
    let mut access_point_device = WifiDevice {
        interface: interfaces.access_point,
    };

    let default_credentials =
        WifiCredentials::from_strs(WIFI_SSID, WIFI_PASSWORD).expect("invalid default Wi-Fi");
    let mut credentials = load_saved_wifi_credentials().unwrap_or(default_credentials);
    let mut wifi_uart = WifiUartReceiver::new();
    let mut force_provisioning = false;
    let mut initial_provision_action = None;

    loop {
        if !force_provisioning && connect_station(&mut wifi_controller, credentials) {
            if let Some(action) = run_station_server(
                &mut station_device,
                &mut wifi_controller,
                &mut stm_uart,
                &mut stm_nrst,
                &mut stm_boot0,
                credentials,
                &mut wifi_uart,
            ) {
                match action {
                    WifiAction::Credentials(updated_credentials) => {
                        initial_provision_action =
                            Some(WifiAction::Credentials(updated_credentials));
                        credentials = updated_credentials;
                        force_provisioning = true;
                    }
                    WifiAction::ClearCredentials => {
                        initial_provision_action = Some(WifiAction::ClearCredentials);
                        force_provisioning = true;
                    }
                }
            }
        } else {
            let action = run_provisioning_server(
                &mut access_point_device,
                &mut wifi_controller,
                &mut stm_uart,
                &mut stm_nrst,
                &mut stm_boot0,
                &mut wifi_uart,
                initial_provision_action.take(),
            );
            match action {
                WifiAction::Credentials(updated_credentials) => {
                    save_wifi_credentials(updated_credentials);
                    credentials = updated_credentials;
                    force_provisioning = false;
                }
                WifiAction::ClearCredentials => {
                    clear_wifi_credentials();
                    force_provisioning = true;
                }
            }
        }
    }
}
fn station_config(credentials: WifiCredentials) -> StationConfig {
    StationConfig::default()
        .with_ssid(credentials.ssid())
        .with_password(credentials.password().into())
}
fn connect_station(
    wifi_controller: &mut esp_radio::wifi::WifiController<'_>,
    credentials: WifiCredentials,
) -> bool {
    let wifi_config = WifiConfig::Station(station_config(credentials));

    if wifi_controller.set_config(&wifi_config).is_err() {
        warn!("Failed to configure Wi-Fi station");
        return false;
    }

    info!("Connecting to Wi-Fi '{}'", credentials.ssid());
    for attempt in 1..=WIFI_CONNECT_ATTEMPTS {
        if block_on(wifi_controller.connect_async()).is_ok() {
            info!("Connected to Wi-Fi '{}'", credentials.ssid());
            return true;
        }

        warn!(
            "Wi-Fi connect failed ({}/{}), retrying...",
            attempt, WIFI_CONNECT_ATTEMPTS
        );
        wait_millis(1_000);
    }

    warn!("Wi-Fi station connection failed, entering setup AP");
    false
}
fn start_provisioning_ap(wifi_controller: &mut esp_radio::wifi::WifiController<'_>) {
    if wifi_controller.is_connected() {
        info!("Disconnecting Wi-Fi station before setup AP");
        if block_on(wifi_controller.disconnect_async()).is_err() {
            warn!("Failed to disconnect Wi-Fi station before setup AP");
        }
        wait_millis(200);
    }

    let access_point_config = AccessPointConfig::default()
        .with_ssid(SETUP_AP_SSID)
        .with_auth_method(AuthenticationMethod::Wpa2Personal)
        .with_password(SETUP_AP_PASSWORD.into())
        .with_channel(1)
        .with_max_connections(4);
    let wifi_config = WifiConfig::AccessPoint(access_point_config);

    while wifi_controller.set_config(&wifi_config).is_err() {
        warn!("Failed to start setup AP, retrying...");
        wait_millis(1_000);
    }

    info!(
        "Setup AP '{}' started, password '{}'",
        SETUP_AP_SSID, SETUP_AP_PASSWORD
    );
    info!("Open http://192.168.4.1/");
}
fn setup_ap_config() -> AccessPointConfig {
    AccessPointConfig::default()
        .with_ssid(SETUP_AP_SSID)
        .with_auth_method(AuthenticationMethod::Wpa2Personal)
        .with_password(SETUP_AP_PASSWORD.into())
        .with_channel(1)
        .with_max_connections(4)
}
fn try_connect_while_setup_ap(
    wifi_controller: &mut esp_radio::wifi::WifiController<'_>,
    credentials: WifiCredentials,
) -> bool {
    if wifi_controller.is_connected() {
        let _ = block_on(wifi_controller.disconnect_async());
        wait_millis(200);
    }

    let wifi_config =
        WifiConfig::AccessPointStation(station_config(credentials), setup_ap_config());

    if wifi_controller.set_config(&wifi_config).is_err() {
        warn!("Failed to configure AP+STA Wi-Fi");
        return false;
    }

    info!(
        "Checking Wi-Fi credentials for '{}' while setup AP remains active",
        credentials.ssid()
    );
    for attempt in 1..=WIFI_CONNECT_ATTEMPTS {
        if block_on(wifi_controller.connect_async()).is_ok() {
            info!("Wi-Fi credentials accepted for '{}'", credentials.ssid());
            return true;
        }

        warn!(
            "Wi-Fi credential check failed ({}/{})",
            attempt, WIFI_CONNECT_ATTEMPTS
        );
        wait_millis(1_000);
    }

    restore_setup_ap_only(wifi_controller);
    false
}
fn restore_setup_ap_only(wifi_controller: &mut esp_radio::wifi::WifiController<'_>) {
    warn!("Wi-Fi credential check failed, restoring setup AP only");
    if wifi_controller.is_connected() {
        let _ = block_on(wifi_controller.disconnect_async());
        wait_millis(200);
    }

    let wifi_config = WifiConfig::AccessPoint(setup_ap_config());
    while wifi_controller.set_config(&wifi_config).is_err() {
        warn!("Failed to restore setup AP after Wi-Fi failure, retrying...");
        wait_millis(500);
    }
}
fn create_net_interface(device: &mut WifiDevice, random_seed: u64) -> NetInterface {
    let mac = EthernetAddress::from_bytes(&device.interface.mac_address());
    let mut net_config = NetConfig::new(HardwareAddress::Ethernet(mac));
    net_config.random_seed = random_seed;
    NetInterface::new(net_config, device, smoltcp_now())
}

#[allow(
    clippy::large_stack_frames,
    reason = "flash record is a fixed 108-byte aligned buffer used only during credential saving"
)]
fn save_wifi_credentials(credentials: WifiCredentials) -> bool {
    if load_saved_wifi_credentials() == Some(credentials) {
        info!(
            "Wi-Fi credentials for '{}' already saved",
            credentials.ssid()
        );
        return true;
    }

    let record = AlignedWifiRecord(credentials_to_record(credentials));

    let unlock_result = unsafe { esp_rom_spiflash_unlock() };
    if unlock_result != 0 {
        warn!("Failed to unlock ESP flash for Wi-Fi credentials");
        return false;
    }

    let erase_result =
        unsafe { esp_rom_spiflash_erase_sector(WIFI_STORE_FLASH_OFFSET / WIFI_STORE_SECTOR_SIZE) };
    if erase_result != 0 {
        warn!(
            "Failed to erase Wi-Fi credentials flash sector: {}",
            erase_result
        );
        return false;
    }

    let write_result = unsafe {
        esp_rom_spiflash_write(
            WIFI_STORE_FLASH_OFFSET,
            record.0.as_ptr().cast::<u32>(),
            WIFI_STORE_RECORD_LEN as u32,
        )
    };
    if write_result != 0 {
        warn!(
            "Failed to write Wi-Fi credentials to flash: {}",
            write_result
        );
        return false;
    }

    info!("Saved Wi-Fi credentials for '{}'", credentials.ssid());
    true
}
fn clear_wifi_credentials() -> bool {
    let unlock_result = unsafe { esp_rom_spiflash_unlock() };
    if unlock_result != 0 {
        warn!("Failed to unlock ESP flash for Wi-Fi credentials clear");
        return false;
    }

    let erase_result =
        unsafe { esp_rom_spiflash_erase_sector(WIFI_STORE_FLASH_OFFSET / WIFI_STORE_SECTOR_SIZE) };
    if erase_result != 0 {
        warn!(
            "Failed to clear Wi-Fi credentials flash sector: {}",
            erase_result
        );
        return false;
    }

    info!("Cleared saved Wi-Fi credentials");
    true
}
fn flash_read_wifi_record(record: &mut AlignedWifiRecord) -> Result<(), i32> {
    let result = unsafe {
        esp_rom_spiflash_read(
            WIFI_STORE_FLASH_OFFSET,
            record.0.as_mut_ptr().cast::<u32>(),
            WIFI_STORE_RECORD_LEN as u32,
        )
    };
    if result == 0 { Ok(()) } else { Err(result) }
}
fn credentials_to_record(credentials: WifiCredentials) -> [u8; WIFI_STORE_RECORD_LEN] {
    let mut record = [0u8; WIFI_STORE_RECORD_LEN];
    let ssid_start = 8;
    let password_start = ssid_start + WIFI_CREDENTIAL_SSID_MAX;
    let checksum_start = WIFI_STORE_RECORD_LEN - 4;

    record[..4].copy_from_slice(WIFI_STORE_MAGIC);
    record[4] = WIFI_STORE_VERSION;
    record[5] = credentials.ssid_len as u8;
    record[6] = credentials.password_len as u8;
    record[7] = 0;
    record[ssid_start..ssid_start + WIFI_CREDENTIAL_SSID_MAX].copy_from_slice(&credentials.ssid);
    record[password_start..password_start + WIFI_CREDENTIAL_PASSWORD_MAX]
        .copy_from_slice(&credentials.password);

    let checksum = checksum32(&record[..checksum_start]);
    record[checksum_start..].copy_from_slice(&checksum.to_le_bytes());
    record
}
fn credentials_from_record(record: &[u8; WIFI_STORE_RECORD_LEN]) -> Option<WifiCredentials> {
    let ssid_start = 8;
    let password_start = ssid_start + WIFI_CREDENTIAL_SSID_MAX;
    let checksum_start = WIFI_STORE_RECORD_LEN - 4;

    if &record[..4] != WIFI_STORE_MAGIC || record[4] != WIFI_STORE_VERSION {
        return None;
    }

    let stored_checksum = u32::from_le_bytes([
        record[checksum_start],
        record[checksum_start + 1],
        record[checksum_start + 2],
        record[checksum_start + 3],
    ]);
    if checksum32(&record[..checksum_start]) != stored_checksum {
        warn!("Saved Wi-Fi credentials checksum mismatch");
        return None;
    }

    let ssid_len = record[5] as usize;
    let password_len = record[6] as usize;
    if ssid_len == 0
        || ssid_len > WIFI_CREDENTIAL_SSID_MAX
        || password_len > WIFI_CREDENTIAL_PASSWORD_MAX
    {
        return None;
    }

    let ssid_slice = &record[ssid_start..ssid_start + ssid_len];
    let password_slice = &record[password_start..password_start + password_len];
    if core::str::from_utf8(ssid_slice).is_err() || core::str::from_utf8(password_slice).is_err() {
        return None;
    }

    let mut credentials = WifiCredentials {
        ssid: [0; WIFI_CREDENTIAL_SSID_MAX],
        ssid_len,
        password: [0; WIFI_CREDENTIAL_PASSWORD_MAX],
        password_len,
    };
    credentials.ssid[..ssid_len].copy_from_slice(ssid_slice);
    credentials.password[..password_len].copy_from_slice(password_slice);
    Some(credentials)
}
fn checksum32(bytes: &[u8]) -> u32 {
    let mut hash = 0x811C_9DC5u32;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[allow(
    clippy::large_stack_frames,
    reason = "network socket buffers intentionally live for the whole station loop"
)]
fn run_station_server(
    device: &mut WifiDevice,
    wifi_controller: &mut esp_radio::wifi::WifiController<'_>,
    stm_uart: &mut Uart<'_, Blocking>,
    stm_nrst: &mut Output<'_>,
    stm_boot0: &mut Output<'_>,
    credentials: WifiCredentials,
    wifi_uart: &mut WifiUartReceiver,
) -> Option<WifiAction> {
    let mut net_interface = create_net_interface(device, 0x32c6_0001);

    let mut socket_storage = [SocketStorage::EMPTY, SocketStorage::EMPTY];
    let mut sockets = SocketSet::new(&mut socket_storage[..]);

    let dhcp_handle = sockets.add(dhcpv4::Socket::new());

    let mut tcp_rx_storage = [0u8; 4096];
    let mut tcp_tx_storage = [0u8; 4096];
    let tcp_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut tcp_rx_storage[..]),
        tcp::SocketBuffer::new(&mut tcp_tx_storage[..]),
    ));

    let mut has_ip = false;
    let mut reported_ready = false;
    let mut last_tcp_state = tcp::State::Closed;
    let mut http_session = HttpSession::new();
    let mut pending_action = None;
    let mut switch_started = None;
    listen_http_socket(
        sockets.get_mut::<tcp::Socket>(tcp_handle),
        &mut http_session,
    );
    info!("Waiting for an IP address from the router...");

    loop {
        if !wifi_controller.is_connected() {
            info!("Wi-Fi disconnected, reconnecting...");
            has_ip = false;
            reported_ready = false;
            net_interface.update_ip_addrs(|addresses| addresses.clear());
            net_interface.routes_mut().remove_default_ipv4_route();
            sockets.get_mut::<dhcpv4::Socket>(dhcp_handle).reset();
            sockets.get_mut::<tcp::Socket>(tcp_handle).abort();
            last_tcp_state = tcp::State::Closed;
            http_session.reset();

            if !connect_station(wifi_controller, credentials) {
                return None;
            }

            info!("Wi-Fi reconnected");
        }

        net_interface.poll(smoltcp_now(), device, &mut sockets);

        let had_ip = has_ip;
        handle_dhcp(
            &mut net_interface,
            &mut sockets,
            dhcp_handle,
            &mut has_ip,
            credentials.ssid(),
        );
        if has_ip && (!had_ip || !reported_ready) {
            send_wifi_uart_status(
                stm_uart,
                NetworkMode::Station,
                credentials,
                STATION_FALLBACK_PAGE,
            );
            reported_ready = true;
        }

        if has_ip {
            handle_http(
                &mut sockets,
                tcp_handle,
                stm_uart,
                stm_nrst,
                stm_boot0,
                &mut http_session,
                &mut last_tcp_state,
                NetworkMode::Station,
                ProvisionStatus::Success,
                &mut pending_action,
            );
        }

        poll_wifi_uart(
            stm_uart,
            wifi_uart,
            NetworkMode::Station,
            credentials,
            STATION_FALLBACK_PAGE,
            &mut pending_action,
        );

        if let Some(action) = maybe_take_pending_action(
            &mut pending_action,
            &mut switch_started,
            &mut sockets,
            tcp_handle,
        ) {
            return Some(action);
        }

        wait_millis(5);
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "network socket buffers intentionally live for the whole provisioning loop"
)]
fn run_provisioning_server(
    device: &mut WifiDevice,
    wifi_controller: &mut esp_radio::wifi::WifiController<'_>,
    stm_uart: &mut Uart<'_, Blocking>,
    stm_nrst: &mut Output<'_>,
    stm_boot0: &mut Output<'_>,
    wifi_uart: &mut WifiUartReceiver,
    initial_action: Option<WifiAction>,
) -> WifiAction {
    start_provisioning_ap(wifi_controller);

    let mut net_interface = create_net_interface(device, 0x32c6_0002);
    net_interface.update_ip_addrs(|addresses| {
        addresses.clear();
        addresses
            .push(IpCidr::Ipv4(Ipv4Cidr::new(SETUP_AP_IP, 24)))
            .ok();
    });
    net_interface.routes_mut().remove_default_ipv4_route();

    let mut socket_storage = [SocketStorage::EMPTY, SocketStorage::EMPTY];
    let mut sockets = SocketSet::new(&mut socket_storage[..]);

    let mut dhcp_rx_metadata = [udp::PacketMetadata::EMPTY; 4];
    let mut dhcp_tx_metadata = [udp::PacketMetadata::EMPTY; 4];
    let mut dhcp_rx_storage = [0u8; 1024];
    let mut dhcp_tx_storage = [0u8; 1024];
    let dhcp_server_handle = sockets.add(udp::Socket::new(
        udp::PacketBuffer::new(&mut dhcp_rx_metadata[..], &mut dhcp_rx_storage[..]),
        udp::PacketBuffer::new(&mut dhcp_tx_metadata[..], &mut dhcp_tx_storage[..]),
    ));

    let mut tcp_rx_storage = [0u8; 4096];
    let mut tcp_tx_storage = [0u8; 4096];
    let tcp_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut tcp_rx_storage[..]),
        tcp::SocketBuffer::new(&mut tcp_tx_storage[..]),
    ));

    let mut last_tcp_state = tcp::State::Closed;
    let mut http_session = HttpSession::new();
    let mut dhcp_server = SetupDhcpServer::new();
    let mut pending_action = initial_action;
    let mut switch_started = None;
    let mut provision_status = ProvisionStatus::Idle;
    let mut success_started = None;
    let mut success_credentials = None;
    bind_setup_dhcp(sockets.get_mut::<udp::Socket>(dhcp_server_handle));
    listen_http_socket(
        sockets.get_mut::<tcp::Socket>(tcp_handle),
        &mut http_session,
    );
    let setup_credentials =
        WifiCredentials::from_strs(SETUP_AP_SSID, SETUP_AP_PASSWORD).expect("invalid setup AP");
    send_wifi_uart_status(
        stm_uart,
        NetworkMode::Provisioning,
        setup_credentials,
        "192.168.4.1",
    );

    loop {
        net_interface.poll(smoltcp_now(), device, &mut sockets);
        handle_setup_dhcp(&mut sockets, dhcp_server_handle, &mut dhcp_server);
        handle_http(
            &mut sockets,
            tcp_handle,
            stm_uart,
            stm_nrst,
            stm_boot0,
            &mut http_session,
            &mut last_tcp_state,
            NetworkMode::Provisioning,
            provision_status,
            &mut pending_action,
        );
        poll_wifi_uart(
            stm_uart,
            wifi_uart,
            NetworkMode::Provisioning,
            setup_credentials,
            "192.168.4.1",
            &mut pending_action,
        );

        if let Some(action) = maybe_take_pending_action(
            &mut pending_action,
            &mut switch_started,
            &mut sockets,
            tcp_handle,
        ) {
            match action {
                WifiAction::Credentials(updated_credentials) => {
                    sockets.get_mut::<tcp::Socket>(tcp_handle).abort();
                    http_session.reset();
                    provision_status = ProvisionStatus::Connecting;
                    info!("Wi-Fi provisioning status: {:?}", provision_status);
                    send_wifi_uart_status(
                        stm_uart,
                        NetworkMode::Provisioning,
                        setup_credentials,
                        "192.168.4.1",
                    );

                    if try_connect_while_setup_ap(wifi_controller, updated_credentials) {
                        provision_status = ProvisionStatus::Success;
                        info!("Wi-Fi provisioning status: {:?}", provision_status);
                        save_wifi_credentials(updated_credentials);
                        success_started = Some(Instant::now());
                        success_credentials = Some(updated_credentials);
                    } else {
                        provision_status = ProvisionStatus::Fail;
                        info!("Wi-Fi provisioning status: {:?}", provision_status);
                        success_started = None;
                        success_credentials = None;
                        send_wifi_uart_status(
                            stm_uart,
                            NetworkMode::Provisioning,
                            setup_credentials,
                            "192.168.4.1",
                        );
                    }
                    listen_http_socket(
                        sockets.get_mut::<tcp::Socket>(tcp_handle),
                        &mut http_session,
                    );
                }
                WifiAction::ClearCredentials => {
                    clear_wifi_credentials();
                    provision_status = ProvisionStatus::Idle;
                    success_started = None;
                    success_credentials = None;
                    send_wifi_uart_status(
                        stm_uart,
                        NetworkMode::Provisioning,
                        setup_credentials,
                        "192.168.4.1",
                    );
                }
            }
        }

        if let Some(started) = success_started
            && started.elapsed() > Duration::from_millis(PROVISION_SUCCESS_HOLD_MS)
            && let Some(credentials) = success_credentials
        {
            return WifiAction::Credentials(credentials);
        }

        wait_millis(5);
    }
}
fn maybe_take_pending_action(
    pending_action: &mut Option<WifiAction>,
    switch_started: &mut Option<Instant>,
    sockets: &mut SocketSet<'_>,
    tcp_handle: smoltcp::iface::SocketHandle,
) -> Option<WifiAction> {
    if pending_action.is_none() {
        return None;
    }

    let started = switch_started.get_or_insert_with(Instant::now);
    let socket = sockets.get_mut::<tcp::Socket>(tcp_handle);

    if !socket.is_active() || started.elapsed() > Duration::from_millis(1_500) {
        socket.abort();
        switch_started.take();
        return pending_action.take();
    }

    None
}
fn handle_dhcp(
    net_interface: &mut NetInterface,
    sockets: &mut SocketSet<'_>,
    dhcp_handle: smoltcp::iface::SocketHandle,
    has_ip: &mut bool,
    ssid: &str,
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
            info!("Open http://<IP>/ on a phone connected to '{}'", ssid);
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
fn handle_setup_dhcp(
    sockets: &mut SocketSet<'_>,
    dhcp_server_handle: smoltcp::iface::SocketHandle,
    dhcp_server: &mut SetupDhcpServer,
) {
    let socket = sockets.get_mut::<udp::Socket>(dhcp_server_handle);

    if !bind_setup_dhcp(socket) {
        return;
    }

    while socket.can_recv() {
        let Ok((length, _metadata)) = socket.recv_slice(&mut dhcp_server.request) else {
            break;
        };
        info!("Setup DHCP request received: {} bytes", length);

        let Some(response_length) = build_dhcp_response(
            &dhcp_server.request[..length],
            &mut dhcp_server.response[..],
        ) else {
            warn!("Ignored unsupported DHCP packet");
            continue;
        };

        let metadata = udp::UdpMetadata {
            endpoint: IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::BROADCAST), 68),
            local_address: Some(IpAddress::Ipv4(SETUP_AP_IP)),
            meta: Default::default(),
        };
        if socket
            .send_slice(&dhcp_server.response[..response_length], metadata)
            .is_err()
        {
            warn!("Failed to send setup DHCP response");
        } else {
            info!("Setup DHCP response queued: {} bytes", response_length);
        }
    }
}
fn bind_setup_dhcp(socket: &mut udp::Socket<'_>) -> bool {
    if socket.is_open() {
        return true;
    }

    match socket.bind(67) {
        Ok(()) => true,
        Err(_) => {
            warn!("Failed to bind setup DHCP server");
            false
        }
    }
}
fn build_dhcp_response(request: &[u8], response: &mut [u8]) -> Option<usize> {
    const DHCP_BOOTREQUEST: u8 = 1;
    const DHCP_BOOTREPLY: u8 = 2;
    const DHCP_DISCOVER: u8 = 1;
    const DHCP_OFFER: u8 = 2;
    const DHCP_REQUEST: u8 = 3;
    const DHCP_ACK: u8 = 5;
    const DHCP_MAGIC_COOKIE: &[u8; 4] = b"\x63\x82\x53\x63";

    if request.len() < 240
        || response.len() < 300
        || request[0] != DHCP_BOOTREQUEST
        || request[1] != 1
        || request[2] != 6
        || &request[236..240] != DHCP_MAGIC_COOKIE
    {
        return None;
    }

    let response_type = match dhcp_message_type(request)? {
        DHCP_DISCOVER => DHCP_OFFER,
        DHCP_REQUEST => DHCP_ACK,
        _ => return None,
    };

    response.fill(0);
    response[0] = DHCP_BOOTREPLY;
    response[1] = request[1];
    response[2] = request[2];
    response[3] = 0;
    response[4..8].copy_from_slice(&request[4..8]);
    response[8..12].copy_from_slice(&request[8..12]);
    response[16..20].copy_from_slice(&SETUP_CLIENT_IP.octets());
    response[20..24].copy_from_slice(&SETUP_AP_IP.octets());
    response[28..44].copy_from_slice(&request[28..44]);
    response[236..240].copy_from_slice(DHCP_MAGIC_COOKIE);

    let mut offset = 240;
    push_dhcp_option(response, &mut offset, 53, &[response_type])?;
    push_dhcp_option(response, &mut offset, 54, &SETUP_AP_IP.octets())?;
    push_dhcp_option(response, &mut offset, 51, &3600u32.to_be_bytes())?;
    push_dhcp_option(response, &mut offset, 1, &SETUP_NETMASK.octets())?;
    push_dhcp_option(response, &mut offset, 3, &SETUP_AP_IP.octets())?;
    push_dhcp_option(response, &mut offset, 6, &SETUP_AP_IP.octets())?;

    if offset >= response.len() {
        return None;
    }

    response[offset] = 255;
    Some(offset + 1)
}
fn dhcp_message_type(packet: &[u8]) -> Option<u8> {
    let mut index = 240;

    while index < packet.len() {
        let option = packet[index];
        index += 1;

        match option {
            0 => {}
            255 => break,
            _ => {
                if index >= packet.len() {
                    return None;
                }

                let option_len = packet[index] as usize;
                index += 1;

                if index + option_len > packet.len() {
                    return None;
                }

                if option == 53 && option_len == 1 {
                    return Some(packet[index]);
                }

                index += option_len;
            }
        }
    }

    None
}
fn push_dhcp_option(packet: &mut [u8], offset: &mut usize, option: u8, value: &[u8]) -> Option<()> {
    if value.len() > u8::MAX as usize || *offset + value.len() + 2 > packet.len() {
        return None;
    }

    packet[*offset] = option;
    packet[*offset + 1] = value.len() as u8;
    packet[*offset + 2..*offset + 2 + value.len()].copy_from_slice(value);
    *offset += value.len() + 2;
    Some(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "HTTP handler wires sockets, STM IO and mode state"
)]
fn handle_http(
    sockets: &mut SocketSet<'_>,
    tcp_handle: smoltcp::iface::SocketHandle,
    stm_uart: &mut Uart<'_, Blocking>,
    stm_nrst: &mut Output<'_>,
    stm_boot0: &mut Output<'_>,
    session: &mut HttpSession,
    last_tcp_state: &mut tcp::State,
    network_mode: NetworkMode,
    provision_status: ProvisionStatus,
    pending_action: &mut Option<WifiAction>,
) {
    let socket = sockets.get_mut::<tcp::Socket>(tcp_handle);

    if socket.state() != *last_tcp_state {
        info!("HTTP TCP state: {:?}", socket.state());
        *last_tcp_state = socket.state();
    }

    if !socket.is_open() {
        listen_http_socket(socket, session);
        return;
    }

    let mut rx = [0u8; HTTP_RX_CHUNK];
    while socket.can_recv() && session.response.is_none() {
        let length = socket.recv_slice(&mut rx).unwrap_or(0);
        if length == 0 {
            break;
        }

        process_http_bytes(
            session,
            &rx[..length],
            stm_uart,
            stm_nrst,
            stm_boot0,
            network_mode,
            provision_status,
            pending_action,
        );
    }

    if let Some(response) = session.response {
        if send_http_response(socket, response, &mut session.response_offset) {
            session.reset();
        }
    } else if socket.state() == tcp::State::CloseWait {
        socket.close();
    }
}
fn listen_http_socket(socket: &mut tcp::Socket<'_>, session: &mut HttpSession) {
    if socket.is_open() {
        return;
    }

    session.reset();
    match socket.listen(HTTP_PORT) {
        Ok(()) => {
            socket.set_timeout(Some(SmolDuration::from_secs(60)));
            socket.set_ack_delay(None);
            info!("HTTP server listening at http://0.0.0.0:{}/", HTTP_PORT);
        }
        Err(_) => warn!("Failed to listen on TCP port {}", HTTP_PORT),
    }
}
#[allow(
    clippy::large_stack_frames,
    clippy::too_many_arguments,
    reason = "HTTP parser wires fixed buffers, STM IO and provisioning state"
)]
fn process_http_bytes(
    session: &mut HttpSession,
    mut bytes: &[u8],
    stm_uart: &mut Uart<'_, Blocking>,
    stm_nrst: &mut Output<'_>,
    stm_boot0: &mut Output<'_>,
    network_mode: NetworkMode,
    provision_status: ProvisionStatus,
    pending_action: &mut Option<WifiAction>,
) {
    while !bytes.is_empty() && session.response.is_none() {
        let is_header = matches!(session.mode, HttpMode::Header { .. });

        if is_header {
            let mut header_complete = false;

            if let HttpMode::Header { length } = &mut session.mode {
                while !bytes.is_empty() {
                    if *length >= HTTP_HEADER_CAPACITY {
                        session.response = Some(HttpResponse::BadRequest);
                        return;
                    }

                    session.header[*length] = bytes[0];
                    *length += 1;
                    bytes = &bytes[1..];

                    if find_headers_end(&session.header[..*length]).is_some() {
                        header_complete = true;
                        break;
                    }
                }
            }

            if header_complete {
                process_http_header(session, network_mode, provision_status);
            }
        } else {
            match &mut session.mode {
                HttpMode::Upload(upload) => {
                    let result = feed_upload(
                        upload,
                        &mut session.flash_buffer,
                        bytes,
                        stm_uart,
                        stm_nrst,
                        stm_boot0,
                    );

                    bytes = &bytes[result.consumed..];

                    if let Some(response) = result.response {
                        session.response = Some(response);
                    }

                    if result.consumed == 0 {
                        break;
                    }
                }
                HttpMode::WifiForm { length, remaining } => {
                    let consumed = bytes.len().min(*remaining);
                    let end = *length + consumed;

                    if end > WIFI_FORM_CAPACITY {
                        session.response = Some(HttpResponse::BadRequest);
                        return;
                    }

                    session.wifi_form[*length..end].copy_from_slice(&bytes[..consumed]);
                    *length = end;
                    *remaining -= consumed;
                    bytes = &bytes[consumed..];

                    if *remaining == 0 {
                        if let Some(credentials) = parse_wifi_form(&session.wifi_form[..*length]) {
                            info!("Wi-Fi credentials received for '{}'", credentials.ssid());
                            *pending_action = Some(WifiAction::Credentials(credentials));
                            session.response = Some(HttpResponse::WifiConnecting);
                        } else {
                            session.response = Some(HttpResponse::BadRequest);
                        }
                    }

                    if consumed == 0 {
                        break;
                    }
                }
                HttpMode::Header { .. } => {
                    session.response = Some(HttpResponse::BadRequest);
                }
            }
        }
    }
}
fn process_http_header(
    session: &mut HttpSession,
    network_mode: NetworkMode,
    provision_status: ProvisionStatus,
) {
    let header_length = match session.mode {
        HttpMode::Header { length } => length,
        HttpMode::Upload(_) | HttpMode::WifiForm { .. } => {
            session.response = Some(HttpResponse::BadRequest);
            return;
        }
    };

    let header = &session.header[..header_length];
    info!(
        "HTTP request header received in {:?}: {} bytes",
        network_mode, header_length
    );

    if request_is(header, b"GET", b"/wifi/status") {
        session.response = Some(match provision_status {
            ProvisionStatus::Idle => HttpResponse::WifiStatusIdle,
            ProvisionStatus::Connecting => HttpResponse::WifiStatusConnecting,
            ProvisionStatus::Success => HttpResponse::WifiStatusSuccess,
            ProvisionStatus::Fail => HttpResponse::WifiStatusFail,
        });
        return;
    }

    if request_is(header, b"GET", b"/wifi/success") {
        session.response = Some(HttpResponse::WifiSuccess);
        return;
    }

    if request_is(header, b"GET", b"/wifi/fail") {
        session.response = Some(HttpResponse::WifiFail);
        return;
    }

    if request_is(header, b"GET", b"/wifi") {
        session.response = Some(HttpResponse::ProvisionIndex);
        return;
    }

    if request_is(header, b"GET", b"/") {
        session.response = Some(match network_mode {
            NetworkMode::Station => HttpResponse::Index,
            NetworkMode::Provisioning => HttpResponse::ProvisionIndex,
        });
        return;
    }

    if network_mode == NetworkMode::Provisioning && request_method_is(header, b"GET") {
        session.response = Some(HttpResponse::ProvisionIndex);
        return;
    }

    if request_is(header, b"POST", b"/wifi") {
        let Some(content_length) = content_length(header) else {
            session.response = Some(HttpResponse::BadRequest);
            return;
        };

        if content_length == 0 || content_length > WIFI_FORM_CAPACITY {
            session.response = Some(HttpResponse::BadRequest);
            return;
        }

        session.mode = HttpMode::WifiForm {
            length: 0,
            remaining: content_length,
        };
        return;
    }

    if network_mode == NetworkMode::Provisioning || !request_is(header, b"POST", b"/flash") {
        session.response = Some(HttpResponse::BadRequest);
        return;
    }

    let Some(content_length) = content_length(header) else {
        session.response = Some(HttpResponse::BadRequest);
        return;
    };

    if content_length < 8 {
        session.response = Some(HttpResponse::BadRequest);
        return;
    }

    if content_length > STM_FLASH_SIZE {
        session.response = Some(HttpResponse::TooLarge);
        return;
    }

    info!("Receiving STM32 firmware: {} bytes", content_length);
    session.mode = HttpMode::Upload(UploadProgress {
        total: content_length,
        remaining: content_length,
        address: STM_FLASH_BASE,
        buffered: 0,
        started: false,
    });
}
fn parse_wifi_form(body: &[u8]) -> Option<WifiCredentials> {
    let mut ssid = [0u8; WIFI_CREDENTIAL_SSID_MAX];
    let mut ssid_len = None;
    let mut password = [0u8; WIFI_CREDENTIAL_PASSWORD_MAX];
    let mut password_len = Some(0usize);
    let mut start = 0;

    while start <= body.len() {
        let mut end = start;
        while end < body.len() && body[end] != b'&' {
            end += 1;
        }

        let field = &body[start..end];
        if let Some(eq) = field.iter().position(|byte| *byte == b'=') {
            let key = &field[..eq];
            let value = &field[eq + 1..];

            if key == b"ssid" {
                ssid_len = Some(decode_form_value(value, &mut ssid)?);
            } else if key == b"password" {
                password_len = Some(decode_form_value(value, &mut password)?);
            }
        }

        if end == body.len() {
            break;
        }
        start = end + 1;
    }

    let ssid_len = ssid_len?;
    let password_len = password_len?;

    if ssid_len == 0
        || core::str::from_utf8(&ssid[..ssid_len]).is_err()
        || core::str::from_utf8(&password[..password_len]).is_err()
    {
        return None;
    }

    Some(WifiCredentials {
        ssid,
        ssid_len,
        password,
        password_len,
    })
}
fn decode_form_value(input: &[u8], output: &mut [u8]) -> Option<usize> {
    let mut input_index = 0;
    let mut output_index = 0;

    while input_index < input.len() {
        if output_index >= output.len() {
            return None;
        }

        match input[input_index] {
            b'+' => {
                output[output_index] = b' ';
                input_index += 1;
            }
            b'%' => {
                if input_index + 2 >= input.len() {
                    return None;
                }

                let high = hex_value(input[input_index + 1])?;
                let low = hex_value(input[input_index + 2])?;
                output[output_index] = (high << 4) | low;
                input_index += 3;
            }
            byte => {
                output[output_index] = byte;
                input_index += 1;
            }
        }

        output_index += 1;
    }

    Some(output_index)
}
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
fn poll_wifi_uart(
    uart: &mut Uart<'_, Blocking>,
    receiver: &mut WifiUartReceiver,
    network_mode: NetworkMode,
    credentials: WifiCredentials,
    status_page: &str,
    pending_action: &mut Option<WifiAction>,
) {
    let mut bytes = [0u8; 16];
    let _ = uart.check_for_rx_errors();

    while uart.read_ready() {
        let count = match uart.read_buffered(&mut bytes) {
            Ok(count) => count,
            Err(_) => {
                warn!("Wi-Fi setup UART RX error");
                receiver.reset();
                let _ = uart_write_all(uart, WIFI_UART_ERR);
                return;
            }
        };

        if count == 0 {
            break;
        }

        for byte in &bytes[..count] {
            poll_wifi_uart_byte(
                uart,
                receiver,
                *byte,
                network_mode,
                credentials,
                status_page,
                pending_action,
            );
        }
    }
}
#[allow(
    clippy::large_stack_frames,
    reason = "UART Wi-Fi setup may create a fixed-size credential action for the reconnect path"
)]
fn poll_wifi_uart_byte(
    uart: &mut Uart<'_, Blocking>,
    receiver: &mut WifiUartReceiver,
    byte: u8,
    network_mode: NetworkMode,
    credentials: WifiCredentials,
    status_page: &str,
    pending_action: &mut Option<WifiAction>,
) {
    match byte {
        b'\r' => {}
        b'\n' => {
            let frame = &receiver.buffer[..receiver.length];
            if frame == WIFI_UART_STATUS_REQUEST {
                send_wifi_uart_status(uart, network_mode, credentials, status_page);
            } else if frame == WIFI_UART_CLEAR {
                warn!("Wi-Fi credentials clear requested from STM32");
                *pending_action = Some(WifiAction::ClearCredentials);
                let _ = uart_write_all(uart, WIFI_UART_ACK);
                let setup_credentials =
                    WifiCredentials::from_strs(SETUP_AP_SSID, SETUP_AP_PASSWORD)
                        .expect("invalid setup AP");
                send_wifi_uart_status(
                    uart,
                    NetworkMode::Provisioning,
                    setup_credentials,
                    "192.168.4.1",
                );
            } else if let Some(credentials) = parse_wifi_uart_frame(frame) {
                info!(
                    "Wi-Fi credentials received from STM32 for '{}'",
                    credentials.ssid()
                );
                *pending_action = Some(WifiAction::Credentials(credentials));
                let _ = uart_write_all(uart, WIFI_UART_ACK);
            } else if !frame.is_empty() {
                warn!("Invalid Wi-Fi setup frame from STM32");
                let _ = uart_write_all(uart, WIFI_UART_ERR);
            }
            receiver.reset();
        }
        byte => {
            if receiver.length >= receiver.buffer.len() {
                warn!("Wi-Fi setup UART frame too large");
                receiver.reset();
                let _ = uart_write_all(uart, WIFI_UART_ERR);
            } else {
                receiver.buffer[receiver.length] = byte;
                receiver.length += 1;
            }
        }
    }
}
fn send_wifi_uart_status(
    uart: &mut Uart<'_, Blocking>,
    network_mode: NetworkMode,
    credentials: WifiCredentials,
    page: &str,
) {
    match network_mode {
        NetworkMode::Station => {
            let _ = uart_write_all(uart, WIFI_UART_STATUS_PREFIX);
            let _ = uart_write_all(uart, b"CONNECTED:");
            send_wifi_uart_status_payload(uart, credentials, page);
        }
        NetworkMode::Provisioning => {
            let _ = uart_write_all(uart, WIFI_UART_SETUP_PREFIX);
            send_wifi_uart_status_payload(uart, credentials, page);
        }
    }
}
fn send_wifi_uart_status_payload(
    uart: &mut Uart<'_, Blocking>,
    credentials: WifiCredentials,
    page: &str,
) {
    let _ = uart_write_all(uart, credentials.ssid().as_bytes());
    let _ = uart_write_all(uart, &[WIFI_UART_SEPARATOR]);
    let _ = uart_write_all(uart, credentials.password().as_bytes());
    let _ = uart_write_all(uart, &[WIFI_UART_SEPARATOR]);
    let _ = uart_write_all(uart, page.as_bytes());
    let _ = uart_write_all(uart, b"\n");
}
fn parse_wifi_uart_frame(frame: &[u8]) -> Option<WifiCredentials> {
    if !frame.starts_with(WIFI_UART_PREFIX) {
        return None;
    }

    let payload = &frame[WIFI_UART_PREFIX.len()..];
    let separator = payload
        .iter()
        .position(|byte| *byte == WIFI_UART_SEPARATOR)?;
    let ssid = core::str::from_utf8(&payload[..separator]).ok()?;
    let password = core::str::from_utf8(&payload[separator + 1..]).ok()?;
    WifiCredentials::from_strs(ssid, password)
}
fn feed_upload(
    upload: &mut UploadProgress,
    flash_buffer: &mut [u8; STM_WRITE_CHUNK],
    bytes: &[u8],
    stm_uart: &mut Uart<'_, Blocking>,
    stm_nrst: &mut Output<'_>,
    stm_boot0: &mut Output<'_>,
) -> UploadFeedResult {
    let mut consumed = 0;
    let limit = bytes.len().min(upload.remaining);

    while consumed < limit {
        let available = STM_WRITE_CHUNK - upload.buffered;
        let to_copy = available.min(limit - consumed);
        let end = upload.buffered + to_copy;
        flash_buffer[upload.buffered..end].copy_from_slice(&bytes[consumed..consumed + to_copy]);
        upload.buffered = end;
        upload.remaining -= to_copy;
        consumed += to_copy;

        if !upload.started && upload.buffered >= 8 {
            if let Err(error) = validate_firmware_vector(&flash_buffer[..8]) {
                warn!("Firmware vector validation failed: {:?}", error);
                stm_reset_to_application(stm_nrst, stm_boot0);
                return UploadFeedResult {
                    consumed,
                    response: Some(HttpResponse::FlashError),
                };
            }

            if let Err(error) =
                stm_enter_bootloader(stm_uart, stm_nrst, stm_boot0)
            {
                warn!("STM32 bootloader entry failed: {:?}", error);

                stm_reset_to_application(stm_nrst, stm_boot0);

                return UploadFeedResult {
                    consumed,
                    response: Some(HttpResponse::FlashError),
                };
            }
            if let Err(error) = stm_mass_erase(stm_uart) {
                warn!("STM32 flash erase failed: {:?}", error);
                stm_reset_to_application(stm_nrst, stm_boot0);
                return UploadFeedResult {
                    consumed,
                    response: Some(HttpResponse::FlashError),
                };
            }

            upload.started = true;
        }

        if upload.started && upload.buffered == STM_WRITE_CHUNK {
            if let Err(error) = stm_write_and_verify(stm_uart, upload.address, flash_buffer) {
                warn!(
                    "STM32 write failed at 0x{:08X}: {:?}",
                    upload.address, error
                );
                stm_reset_to_application(stm_nrst, stm_boot0);
                return UploadFeedResult {
                    consumed,
                    response: Some(HttpResponse::FlashError),
                };
            }

            upload.address += STM_WRITE_CHUNK as u32;
            upload.buffered = 0;
            flash_buffer.fill(0xFF);
            info!(
                "STM32 programmed {}/{} bytes",
                upload.total - upload.remaining,
                upload.total
            );
        }
    }

    if upload.remaining == 0 {
        if !upload.started {
            warn!("STM32 upload ended before bootloader start");
            return UploadFeedResult {
                consumed,
                response: Some(HttpResponse::FlashError),
            };
        }

        if upload.buffered > 0 {
            let padded = align_up(upload.buffered, 8);
            flash_buffer[upload.buffered..padded].fill(0xFF);

            if let Err(error) =
                stm_write_and_verify(stm_uart, upload.address, &flash_buffer[..padded])
            {
                warn!(
                    "STM32 final write failed at 0x{:08X}: {:?}",
                    upload.address, error
                );
                stm_reset_to_application(stm_nrst, stm_boot0);
                return UploadFeedResult {
                    consumed,
                    response: Some(HttpResponse::FlashError),
                };
            }
        }

        stm_reset_to_application(stm_nrst, stm_boot0);
        info!("STM32 firmware upload complete");
        return UploadFeedResult {
            consumed,
            response: Some(HttpResponse::FlashOk),
        };
    }

    UploadFeedResult {
        consumed,
        response: None,
    }
}
fn response_page(response: HttpResponse) -> &'static [u8] {
    match response {
        HttpResponse::Index => HTTP_INDEX,
        HttpResponse::ProvisionIndex => HTTP_PROVISION_INDEX,
        HttpResponse::WifiConnecting => HTTP_WIFI_CONNECTING,
        HttpResponse::WifiSuccess => HTTP_WIFI_SUCCESS,
        HttpResponse::WifiFail => HTTP_WIFI_FAIL,
        HttpResponse::WifiStatusIdle => HTTP_WIFI_STATUS_IDLE,
        HttpResponse::WifiStatusConnecting => HTTP_WIFI_STATUS_CONNECTING,
        HttpResponse::WifiStatusSuccess => HTTP_WIFI_STATUS_SUCCESS,
        HttpResponse::WifiStatusFail => HTTP_WIFI_STATUS_FAIL,
        HttpResponse::FlashOk => HTTP_FLASH_OK,
        HttpResponse::FlashError => HTTP_FLASH_ERROR,
        HttpResponse::BadRequest => HTTP_BAD_REQUEST,
        HttpResponse::TooLarge => HTTP_TOO_LARGE,
    }
}
fn send_http_response(
    socket: &mut tcp::Socket<'_>,
    response: HttpResponse,
    response_offset: &mut usize,
) -> bool {
    let page = response_page(response);

    while *response_offset < page.len() {
        if !socket.can_send() {
            return false;
        }

        match socket.send_slice(&page[*response_offset..]) {
            Ok(0) => return false,
            Ok(sent) => *response_offset += sent,
            Err(_) => {
                warn!("Failed to queue HTTP response");
                socket.abort();
                return true;
            }
        }
    }

    info!("HTTP response queued: {} bytes", page.len());
    socket.close();
    true
}
fn find_headers_end(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 2 {
        return None;
    }

    let mut i = 0;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 4] == b"\r\n\r\n" {
            return Some(i + 4);
        }
        i += 1;
    }

    i = 0;
    while i + 1 < bytes.len() {
        if &bytes[i..i + 2] == b"\n\n" {
            return Some(i + 2);
        }
        i += 1;
    }

    None
}
fn request_is(headers: &[u8], method: &[u8], path: &[u8]) -> bool {
    if !headers.starts_with(method) {
        return false;
    }

    let path_start = method.len() + 1;
    let path_end = path_start + path.len();
    headers.get(method.len()) == Some(&b' ')
        && headers.get(path_end) == Some(&b' ')
        && headers.len() > path_end
        && &headers[path_start..path_end] == path
}
fn request_method_is(headers: &[u8], method: &[u8]) -> bool {
    headers.starts_with(method) && headers.get(method.len()) == Some(&b' ')
}
fn content_length(headers: &[u8]) -> Option<usize> {
    let mut start = 0;

    while start < headers.len() {
        let mut end = start;
        while end < headers.len() && headers[end] != b'\n' {
            end += 1;
        }

        let mut line = &headers[start..end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }

        if starts_with_ignore_ascii_case(line, b"content-length:") {
            let mut index = b"content-length:".len();
            while index < line.len() && (line[index] == b' ' || line[index] == b'\t') {
                index += 1;
            }

            let mut value = 0usize;
            let mut has_digit = false;
            while index < line.len() && line[index].is_ascii_digit() {
                has_digit = true;
                value = value.checked_mul(10)?;
                value = value.checked_add((line[index] - b'0') as usize)?;
                index += 1;
            }

            return has_digit.then_some(value);
        }

        start = end + 1;
    }

    None
}
fn starts_with_ignore_ascii_case(bytes: &[u8], prefix: &[u8]) -> bool {
    if bytes.len() < prefix.len() {
        return false;
    }

    let mut i = 0;
    while i < prefix.len() {
        if !bytes[i].eq_ignore_ascii_case(&prefix[i]) {
            return false;
        }
        i += 1;
    }

    true
}
fn validate_firmware_vector(vector: &[u8]) -> Result<(), FlashError> {
    if vector.len() < 8 {
        return Err(FlashError::EmptyFirmware);
    }

    let stack = u32::from_le_bytes([vector[0], vector[1], vector[2], vector[3]]);
    let reset = u32::from_le_bytes([vector[4], vector[5], vector[6], vector[7]]);
    let reset_address = reset & !1;
    let ram_end = STM_RAM_BASE + STM_RAM_SIZE;
    let flash_end = STM_FLASH_BASE + STM_FLASH_SIZE as u32;

    if !(STM_RAM_BASE..=ram_end).contains(&stack) {
        return Err(FlashError::BadVector);
    }

    if reset & 1 == 0 || !(STM_FLASH_BASE..flash_end).contains(&reset_address) {
        return Err(FlashError::BadVector);
    }

    Ok(())
}
fn align_up(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) & !(alignment - 1)
}
fn stm_enter_bootloader(
    uart: &mut Uart<'_, Blocking>,
    nrst: &mut Output<'_>,
    boot0: &mut Output<'_>,
) -> Result<(), FlashError> {
    info!("Entering STM32 ROM bootloader using BOOT0 + NRST");

    // UART для STM ROM bootloader: 8E1
    stm_set_uart_bootloader_mode(uart)?;
    uart_drain(uart);

    // BOOT0 = HIGH
    boot0.set_high();
    wait_millis(50);

    // Reset STM32
    nrst.set_low();
    wait_millis(100);

    // Release reset while BOOT0 remains HIGH
    nrst.set_high();

    // Дать ROM bootloader время стартовать
    wait_millis(200);

    // После захвата BOOT0 можно вернуть LOW
    boot0.set_low();

    uart_drain(uart);

    info!("Synchronizing STM32 ROM bootloader");

    stm_sync_bootloader(uart)
}
fn stm_request_bootloader_from_application(
    uart: &mut Uart<'_, Blocking>,
) -> Result<(), FlashError> {
    stm_set_uart_bootloader_mode(uart)?;
    uart_drain(uart);

    let mut acknowledged = false;
    for _ in 0..5 {
        uart_write_all(uart, STM_BOOTLOADER_MAGIC)?;
        let mut byte = [0u8; 1];
        match uart_read_exact_timeout(uart, &mut byte, 500) {
            Ok(()) if byte[0] == STM_BOOTLOADER_APP_ACK => {
                acknowledged = true;
                break;
            }
            Ok(()) => return Err(FlashError::UnexpectedReply),
            Err(FlashError::Timeout) => wait_millis(50),
            Err(error) => return Err(error),
        }
    }

    if !acknowledged {
        return Err(FlashError::Timeout);
    }

    info!("STM32 application acknowledged bootloader request");
    wait_millis(700);
    stm_set_uart_bootloader_mode(uart)?;
    wait_millis(20);
    uart_drain(uart);
    stm_sync_bootloader(uart)
}
fn stm_set_uart_bootloader_mode(uart: &mut Uart<'_, Blocking>) -> Result<(), FlashError> {
    uart.apply_config(
        &UartConfig::default()
            .with_baudrate(STM_UART_BAUD)
            .with_parity(Parity::Even),
    )
    .map_err(|_| FlashError::Uart)
}
fn stm_reset_to_application(nrst: &mut Output<'_>, boot0: &mut Output<'_>) {
    // Самое важное: перед reset принудительно выбрать boot from user Flash
    boot0.set_low();
    wait_millis(50);

    // NRST open-drain:
    // LOW  = reset active
    // HIGH = release / high-Z для open-drain
    nrst.set_low();
    wait_millis(150);

    nrst.set_high();
    wait_millis(1_000);

    // Оставляем BOOT0 низким и после reset
    boot0.set_low();
}
fn stm_mass_erase(uart: &mut Uart<'_, Blocking>) -> Result<(), FlashError> {
    info!("Erasing STM32 flash");

    match stm_send_command(uart, 0x44) {
        Ok(()) => {
            uart_write_all(uart, &[0xFF, 0xFF, 0x00])?;
            stm_expect_ack(uart, ERASE_TIMEOUT_MS).map_err(|_| FlashError::EraseFailed)
        }
        Err(_) => {
            warn!("Extended erase command was rejected, trying legacy erase");
            stm_send_command(uart, 0x43)?;
            uart_write_all(uart, &[0xFF, 0x00])?;
            stm_expect_ack(uart, ERASE_TIMEOUT_MS).map_err(|_| FlashError::EraseFailed)
        }
    }
}
fn stm_write_and_verify(
    uart: &mut Uart<'_, Blocking>,
    address: u32,
    data: &[u8],
) -> Result<(), FlashError> {
    stm_write_memory(uart, address, data)?;

    let mut verify = [0u8; STM_WRITE_CHUNK];
    stm_read_memory(uart, address, &mut verify[..data.len()])?;

    if verify[..data.len()] != data[..] {
        return Err(FlashError::VerifyFailed);
    }

    Ok(())
}
fn stm_write_memory(
    uart: &mut Uart<'_, Blocking>,
    address: u32,
    data: &[u8],
) -> Result<(), FlashError> {
    if data.is_empty() || data.len() > STM_WRITE_CHUNK {
        return Err(FlashError::TooLarge);
    }

    stm_send_command(uart, 0x31)?;
    stm_send_address(uart, address)?;

    let mut packet = [0u8; STM_WRITE_CHUNK + 2];
    packet[0] = (data.len() - 1) as u8;
    let mut checksum = packet[0];

    let mut index = 0;
    while index < data.len() {
        packet[index + 1] = data[index];
        checksum ^= data[index];
        index += 1;
    }

    packet[data.len() + 1] = checksum;
    uart_write_all(uart, &packet[..data.len() + 2])?;
    stm_expect_ack(uart, ACK_TIMEOUT_MS)
}
fn stm_read_memory(
    uart: &mut Uart<'_, Blocking>,
    address: u32,
    data: &mut [u8],
) -> Result<(), FlashError> {
    if data.is_empty() || data.len() > STM_WRITE_CHUNK {
        return Err(FlashError::TooLarge);
    }

    stm_send_command(uart, 0x11)?;
    stm_send_address(uart, address)?;

    let count = (data.len() - 1) as u8;
    uart_write_all(uart, &[count, !count])?;
    stm_expect_ack(uart, ACK_TIMEOUT_MS)?;
    uart_read_exact_timeout(uart, data, ACK_TIMEOUT_MS)
}
fn stm_send_command(uart: &mut Uart<'_, Blocking>, command: u8) -> Result<(), FlashError> {
    uart_write_all(uart, &[command, !command])?;
    stm_expect_ack(uart, ACK_TIMEOUT_MS)
}
fn stm_sync_bootloader(uart: &mut Uart<'_, Blocking>) -> Result<(), FlashError> {
    let mut last_error = FlashError::Timeout;

    for _ in 0..5 {
        uart_drain(uart);
        uart_write_all(uart, &[0x7F])?;
        match stm_expect_ack(uart, ACK_TIMEOUT_MS) {
            Ok(()) => return Ok(()),
            Err(FlashError::Timeout) => {
                last_error = FlashError::Timeout;
                wait_millis(200);
            }
            Err(error) => return Err(error),
        }
    }

    Err(last_error)
}
fn stm_send_address(uart: &mut Uart<'_, Blocking>, address: u32) -> Result<(), FlashError> {
    let bytes = address.to_be_bytes();
    let checksum = bytes[0] ^ bytes[1] ^ bytes[2] ^ bytes[3];
    uart_write_all(uart, &[bytes[0], bytes[1], bytes[2], bytes[3], checksum])?;
    stm_expect_ack(uart, ACK_TIMEOUT_MS)
}
fn stm_expect_ack(uart: &mut Uart<'_, Blocking>, timeout_ms: u64) -> Result<(), FlashError> {
    let mut byte = [0u8; 1];
    uart_read_exact_timeout(uart, &mut byte, timeout_ms)?;

    match byte[0] {
        0x79 => Ok(()),
        0x1F => Err(FlashError::Nack),
        _ => Err(FlashError::UnexpectedReply),
    }
}
fn uart_write_all(uart: &mut Uart<'_, Blocking>, mut bytes: &[u8]) -> Result<(), FlashError> {
    while !bytes.is_empty() {
        match uart.write(bytes) {
            Ok(0) => {}
            Ok(count) => bytes = &bytes[count..],
            Err(_) => return Err(FlashError::Uart),
        }
    }

    uart.flush().map_err(|_| FlashError::Uart)
}
fn uart_read_exact_timeout(
    uart: &mut Uart<'_, Blocking>,
    mut bytes: &mut [u8],
    timeout_ms: u64,
) -> Result<(), FlashError> {
    let started = Instant::now();

    while !bytes.is_empty() {
        if uart.read_ready() {
            match uart.read_buffered(bytes) {
                Ok(0) => {}
                Ok(count) => {
                    let rest = {
                        let (_, rest) = bytes.split_at_mut(count);
                        rest
                    };
                    bytes = rest;
                }
                Err(error) => return Err(FlashError::UartRx(error)),
            }
        } else if started.elapsed() > Duration::from_millis(timeout_ms) {
            return Err(FlashError::Timeout);
        }
    }

    Ok(())
}
fn uart_drain(uart: &mut Uart<'_, Blocking>) {
    let mut buffer = [0u8; 16];
    let _ = uart.check_for_rx_errors();
    while uart.read_ready() {
        let _ = uart.read_buffered(&mut buffer);
    }
    let _ = uart.check_for_rx_errors();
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
fn load_saved_wifi_credentials() -> Option<WifiCredentials> {
    let mut record = AlignedWifiRecord([0; WIFI_STORE_RECORD_LEN]);
    if let Err(error) = flash_read_wifi_record(&mut record) {
        warn!("Failed to read saved Wi-Fi credentials: {}", error);
        return None;
    }

    let credentials = credentials_from_record(&record.0);
    if let Some(credentials) = credentials {
        info!(
            "Loaded saved Wi-Fi credentials for '{}'",
            credentials.ssid()
        );
    } else {
        info!("No saved Wi-Fi credentials found");
    }
    credentials
}