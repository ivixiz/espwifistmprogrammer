# ESP32-C6 Wi-Fi STM32 Programmer

Firmware for a Seeed Studio ESP32-C6 board that lets you program a
NUCLEO-G474RE / STM32G474RE over Wi-Fi.

Companion STM32 firmware:
[ivixiz/stmwifiprog](https://github.com/ivixiz/stmwifiprog)

## What This Firmware Does

* Connects the ESP32-C6 to an existing Wi-Fi router as a station.
* If no valid Wi-Fi credentials are stored, starts a setup access point:
  `ESP32C6-STM-SETUP`, password `12345678`, page `http://192.168.4.1/`.
* Serves a small web page on port 80.
* Accepts a raw STM32 `.bin` firmware upload from the browser.
* Sends the `ESPBOOT!` request to the STM32 application over USART1.
* Talks directly to the STM32 ROM UART bootloader and writes the uploaded
  binary to flash address `0x08000000`.
* Verifies the data and resets the STM32 back into the user application.

The STM32 must already run the companion firmware, because that firmware
contains the small UART hook that jumps into the STM32 system bootloader.
Use ST-Link for the first flash, then Wi-Fi updates can be done through this
ESP32 page.

## Current Hardware Wiring

This is the wiring used during development.

| ESP32-C6 board pin | ESP32 signal | NUCLEO-G474RE pin | STM32 signal | Purpose |
| --- | --- | --- | --- | --- |
| D6 / TX | GPIO16 / UART1 TX | D2 / PA10 | USART1_RX | ESP -> STM bootloader UART |
| D7 / RX | GPIO17 / UART1 RX | D6 / PA9 | USART1_TX | STM -> ESP bootloader UART |
| D1 | GPIO1 | NRST / RESET | NRST | Reset STM32 after flashing |
| D2 | GPIO2 | PB8 / BOOT0 | BOOT0 | Force user-flash boot after programming |
| GND | GND | GND | GND | Common ground |

Power note: when both boards are powered from USB, common GND is required, but
bridging `3V3` to `3V3` is usually not needed. Only connect the 3.3 V rails if
you intentionally power one board from the other and understand the power path
on both boards.

`GPIO1` and `GPIO2` are configured as open-drain outputs in the ESP firmware.
`GPIO2` also has an internal pulldown so BOOT0 is kept low for normal STM32
application boot.

## STM32 Pin Assumptions

The companion STM32 project currently uses:

| Function | STM32 pin |
| --- | --- |
| ESP UART TX into STM32 | PA10 / USART1_RX |
| ESP UART RX from STM32 | PA9 / USART1_TX |
| BOOT0 from ESP | PB8 / BOOT0 |
| OLED I2C3 SCL | PA8 |
| OLED I2C3 SDA | PB5 |
| Encoder A | PC7 |
| Encoder B | PB3 |
| Encoder button | PB10 |
| User LED | PA5 |

PB8 is reserved for BOOT0. The OLED was moved from I2C1 to I2C3 so it no
longer conflicts with BOOT0.

## Build and Flash ESP32-C6

```sh
cd /home/dima/Documents/VSCode/Rust/esprust
cargo run --release
```

The runner in `.cargo/config.toml` uses:

```sh
espflash flash --monitor --chip esp32c6 --log-format defmt
```

After flashing, watch the monitor output. When the ESP connects to the router,
it prints a line like:

```text
ESP32 IP address: 192.168.0.68/24
```

Open that IP address from a phone or computer connected to the same router:

```text
http://192.168.0.68/
```

The exact IP comes from your router's DHCP server. `192.168.0.68` is the
address observed in this setup, not a guaranteed address on every network.

## First Wi-Fi Setup

The source contains placeholder defaults:

```rust
const WIFI_SSID: &str = "YOUR_DEFAULT_SSID";
const WIFI_PASSWORD: &str = "YOUR_DEFAULT_PASS";
```

If no valid credentials are saved, the ESP starts the setup AP:

1. Connect your phone to `ESP32C6-STM-SETUP`.
2. Use password `12345678`.
3. Open `http://192.168.4.1/`.
4. Enter the router SSID and password.
5. Wait for the ESP to connect, then open the station IP printed in the serial
   monitor.

Credentials are stored in ESP flash, so the ESP reconnects automatically after
reset.

## Program STM32 Over Wi-Fi

1. Build the STM32 `.bin` from the companion project:

   ```sh
   cd /home/dima/Documents/VSCode/Rust/stmencoled
   cargo build-bin
   ```

2. Open the ESP web page, for example `http://192.168.0.68/`.
3. Select:

   ```text
   /home/dima/Documents/VSCode/Rust/stmencoled/target/thumbv7em-none-eabihf/release/stm32g474.bin
   ```

4. Press `Flash STM32`.
5. The page should show `OK`, and the ESP should reset STM32 into the freshly
   flashed application.

You can also upload from the terminal:

```sh
curl --max-time 120 --include \
  --request POST \
  --header 'Content-Type: application/octet-stream' \
  --data-binary @/home/dima/Documents/VSCode/Rust/stmencoled/target/thumbv7em-none-eabihf/release/stm32g474.bin \
  http://192.168.0.68/flash
```

## Important Notes

* Upload raw `.bin` files. Intel HEX is not parsed by this ESP firmware.
* The STM32 binary must be linked for flash address `0x08000000`.
* The first two words of the binary are validated before erase/write:
  initial stack pointer must point into SRAM, reset vector must point into
  STM32 flash and have the Thumb bit set.
* The UART bootloader protocol uses `115200` baud with even parity.
* If Wi-Fi programming stops working after flashing a different STM32 app,
  make sure that app still includes the `ESPBOOT!` UART hook from
  [ivixiz/stmwifiprog](https://github.com/ivixiz/stmwifiprog).
