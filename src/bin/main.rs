#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_sync::{blocking_mutex::raw::NoopRawMutex, mutex::Mutex, signal::Signal};
use embassy_time::{Duration, Timer};
use esp_hal::{
    Async,
    clock::CpuClock,
    gpio::{Level, Output},
    interrupt::software::SoftwareInterruptControl,
    timer::timg::TimerGroup,
    usb_serial_jtag::{UsbSerialJtag, UsbSerialJtagRx, UsbSerialJtagTx},
};
use esp_radio::{
    esp_now::{BROADCAST_ADDRESS, EspNowManager, EspNowReceiver, EspNowSender, PeerInfo},
    Controller,
};
use heapless::{String, Vec};
use static_cell::StaticCell;

// Import the panic handler
use esp_backtrace as _;

extern crate alloc;

// Helper macro from the esp-hal example
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

// This creates a default app-descriptor required by the esp-idf bootloader.
esp_bootloader_esp_idf::esp_app_desc!();

const CMD_BUFFER_SIZE: usize = 128;

// Helper function to parse a MAC address string like "84:f7:03:a1:b2:c3"
fn parse_mac(s: &str) -> Result<[u8; 6], &'static str> {
    let mut bytes = [0u8; 6];
    for (i, part) in s.split(':').enumerate() {
        if i >= 6 {
            return Err("Too many parts in MAC address");
        }
        bytes[i] = u8::from_str_radix(part, 16).map_err(|_| "Invalid hex in MAC address")?;
    }
    Ok(bytes)
}

// === Command Processor Task ===
// Now handles LED and ESP-NOW commands.
#[embassy_executor::task]
async fn command_processor(
    signal: &'static Signal<NoopRawMutex, String<CMD_BUFFER_SIZE>>,
    led_mutex: &'static Mutex<NoopRawMutex, Output<'static>>,
    tx_mutex: &'static Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>,
    sender_mutex: &'static Mutex<NoopRawMutex, EspNowSender<'static>>,
    manager: &'static EspNowManager<'static>,
) {
    use core::fmt::Write;
    let help_message = "--- Commands ---\r\n\
                        ledon - Turn LED ON\r\n\
                        ledoff - Turn LED OFF\r\n\
                        toggle - Toggle LED\r\n\
                        broadcast <message> - Send message to all peers\r\n\
                        send <mac> <message> - Send message to a specific peer\r\n";

    {
        let mut tx = tx_mutex.lock().await;
        writeln!(tx, "{}Ready.", help_message).unwrap();
        embedded_io_async::Write::flush(&mut *tx).await.unwrap();
    }

    loop {
        let command = signal.wait().await;
        signal.reset();
        let mut led = led_mutex.lock().await;
        let mut tx = tx_mutex.lock().await;

        // Split command into parts (max 3: cmd, arg1, rest)
        let mut parts = command.splitn(3, ' ');
        let cmd = parts.next().unwrap_or("").trim();

        match cmd {
            "ledon" => led.set_low(),
            "ledoff" => led.set_high(),
            "toggle" => led.toggle(),
            "broadcast" => {
                if let Some(message) = parts.next() {
                    let mut sender = sender_mutex.lock().await;
                    let status = sender.send_async(&BROADCAST_ADDRESS, message.as_bytes()).await;
                    writeln!(tx, "Broadcast status: {:?}", status).unwrap();
                } else {
                    writeln!(tx, "Error: broadcast command needs a message.").unwrap();
                }
            }
            "send" => {
                if let (Some(mac_str), Some(message)) = (parts.next(), parts.next()) {
                    match parse_mac(mac_str) {
                        Ok(mac) => {
                            let mut sender = sender_mutex.lock().await;
                            let status = sender.send_async(&mac, message.as_bytes()).await;
                            writeln!(tx, "Send to {:?} status: {:?}", mac, status).unwrap();
                        }
                        Err(e) => {
                            writeln!(tx, "Error parsing MAC '{}': {}", mac_str, e).unwrap();
                        }
                    }
                } else {
                    writeln!(tx, "Error: send command needs a MAC and a message.").unwrap();
                }
            }
            _ => {
                writeln!(tx, "Error: Unknown command '{}'.\r\n", cmd).unwrap();
                writeln!(tx, "{}", help_message).unwrap();
            }
        }
        embedded_io_async::Write::flush(&mut *tx).await.unwrap();
    }
}

// === ESP-NOW Listener Task ===
// Listens for incoming messages and prints them.
#[embassy_executor::task]
async fn listener(
    mut receiver: EspNowReceiver<'static>,
    manager: &'static EspNowManager<'static>,
    tx_mutex: &'static Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>,
) {
    use core::fmt::Write;
    loop {
        let r = receiver.receive_async().await;
        let mut tx = tx_mutex.lock().await;

        writeln!(
            tx,
            "\r\n--- Received ---\r\nFrom: {:02X?}\r\nData: {}\r\n",
            r.info.src_address,
            core::str::from_utf8(r.data()).unwrap_or("<invalid utf8>")
        )
        .unwrap();

        // Automatically add new peers to our list
        if !manager.peer_exists(&r.info.src_address) {
            manager
                .add_peer(PeerInfo {
                    interface: esp_radio::esp_now::EspNowWifiInterface::Sta,
                    peer_address: r.info.src_address,
                    lmk: None,
                    channel: None,
                    encrypt: false,
                })
                .unwrap();
            writeln!(tx, "Added peer {:?}\r\n", r.info.src_address).unwrap();
        }
        embedded_io_async::Write::flush(&mut *tx).await.unwrap();
    }
}

// === Reader Task ===
#[embassy_executor::task]
async fn reader(
    mut rx: UsbSerialJtagRx<'static, Async>,
    signal: &'static Signal<NoopRawMutex, String<CMD_BUFFER_SIZE>>,
    tx_mutex: &'static Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>,
) {
    let mut cmd_buf: Vec<u8, CMD_BUFFER_SIZE> = Vec::new();

    loop {
        let mut buf = [0u8; 1];
        if let Ok(1) = embedded_io_async::Read::read(&mut rx, &mut buf).await {
            let byte = buf[0];
            let mut tx = tx_mutex.lock().await;

            match byte {
                b'\r' | b'\n' => {
                    embedded_io_async::Write::write_all(&mut *tx, b"\r\n").await.unwrap();
                    if !cmd_buf.is_empty() {
                        let command = String::from_utf8(cmd_buf.clone()).unwrap();
                        signal.signal(command);
                        cmd_buf.clear();
                    }
                }
                0x08 | 0x7F => {
                    if !cmd_buf.is_empty() {
                        cmd_buf.pop();
                        embedded_io_async::Write::write_all(&mut *tx, b"\x08 \x08").await.unwrap();
                    }
                }
                // === NEW: Explicitly handle the space character ===
                b' ' => {
                    if cmd_buf.push(b' ').is_ok() {
                        embedded_io_async::Write::write_all(&mut *tx, b" ").await.unwrap();
                    } else {
                        embedded_io_async::Write::write_all(&mut *tx, b"\r\nError: Command too long.\r\n").await.unwrap();
                        cmd_buf.clear();
                    }
                }
                // For any other printable character...
                byte if byte.is_ascii_graphic() => {
                    if cmd_buf.push(byte).is_ok() {
                        embedded_io_async::Write::write_all(&mut *tx, &[byte]).await.unwrap();
                    } else {
                        embedded_io_async::Write::write_all(&mut *tx, b"\r\nError: Command too long.\r\n").await.unwrap();
                        cmd_buf.clear();
                    }
                }
                // Ignore all other control characters
                _ => {}
            }
        }
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    esp_println::logger::init_logger_from_env();
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // === Initialize Shared Resources ===
    let led_pin = Output::new(peripherals.GPIO8, Level::High, esp_hal::gpio::OutputConfig::default());
    static LED_MUTEX: StaticCell<Mutex<NoopRawMutex, Output<'static>>> = StaticCell::new();
    let led_mutex = &*LED_MUTEX.init(Mutex::new(led_pin));

    let (rx, tx) = UsbSerialJtag::new(peripherals.USB_DEVICE)
        .into_async()
        .split();
    static TX_MUTEX: StaticCell<Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>> = StaticCell::new();
    let tx_mutex = &*TX_MUTEX.init(Mutex::new(tx));

    static SIGNAL: StaticCell<Signal<NoopRawMutex, String<CMD_BUFFER_SIZE>>> = StaticCell::new();
    let signal = &*SIGNAL.init(Signal::new());

    // === Initialize Embassy and ESP-NOW ===
    esp_alloc::heap_allocator!(size: 72 * 1024);

    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let esp_radio_ctrl = &*mk_static!(Controller<'static>, esp_radio::init().unwrap());
    let wifi = peripherals.WIFI;
    let (mut controller, interfaces) =
        esp_radio::wifi::new(&esp_radio_ctrl, wifi, Default::default()).unwrap();
    controller.set_mode(esp_radio::wifi::WifiMode::Sta).unwrap();
    controller.start().unwrap();

    let esp_now = interfaces.esp_now;
    esp_now.set_channel(11).unwrap();

    let (manager, sender, receiver) = esp_now.split();
    let manager = &*mk_static!(EspNowManager<'static>, manager);
    let sender = &*mk_static!(Mutex<NoopRawMutex, EspNowSender<'static>>, Mutex::new(sender));

    // === Spawn All Tasks ===
    spawner.spawn(reader(rx, signal, tx_mutex)).unwrap();
    spawner.spawn(command_processor(signal, led_mutex, tx_mutex, sender, manager)).unwrap();
    spawner.spawn(listener(receiver, manager, tx_mutex)).unwrap();

    loop {
        Timer::after(Duration::from_secs(10)).await;
    }
}
