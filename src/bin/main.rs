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
use static_cell::StaticCell;

// Import the terminal crate
use nostd_interactive_terminal::{HistoryConfig, prelude::*, terminal::TerminalReader};

// Import the panic handler
use esp_backtrace as _;

extern crate alloc;

esp_bootloader_esp_idf::esp_app_desc!();

// Helper macro from the esp-hal example
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

// Helper function to parse a MAC address string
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

/// Command processor task - now simplified with the terminal crate
#[embassy_executor::task]
async fn terminal_task(
    mut rx: UsbSerialJtagRx<'static, Async>,
    tx_mutex: &'static Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>,
    led_mutex: &'static Mutex<NoopRawMutex, Output<'static>>,
    sender_mutex: &'static Mutex<NoopRawMutex, EspNowSender<'static>>,
    redraw_signal: &'static Signal<NoopRawMutex, ()>,
) {
    // Create terminal configuration
    let config = TerminalConfig {
        buffer_size: 128,
        prompt: "> ",
        echo: true,
        ansi_enabled: true,
    };

    // Create terminal reader with history
    let history = History::new(HistoryConfig {
        max_entries: 10,
        deduplicate: true,
    });
    let mut reader = TerminalReader::<128>::new(config, Some(history));

    // Display help message
    {
        let mut tx = tx_mutex.lock().await;
        let mut writer = TerminalWriter::new(&mut *tx, true);
        
        writer.writeln("=== ESP32-C3 Interactive Terminal ===\r").await.unwrap();
        writer.writeln("Commands:\r").await.unwrap();
        writer.writeln("  ledon              - Turn LED ON\r").await.unwrap();
        writer.writeln("  ledoff             - Turn LED OFF\r").await.unwrap();
        writer.writeln("  toggle             - Toggle LED\r").await.unwrap();
        writer.writeln("  broadcast <msg>    - Send message to all peers\r").await.unwrap();
        writer.writeln("  send <mac> <msg>   - Send to specific peer\r").await.unwrap();
        writer.writeln("  help               - Show this message\r").await.unwrap();
        writer.writeln("\r").await.unwrap();
    }

    // Main command loop
    loop {
        let mut tx = tx_mutex.lock().await;
        let mut writer = TerminalWriter::new(&mut *tx, true);

        // Read a line from the terminal
        let command = match reader.read_line(&mut rx, &mut writer, Some(redraw_signal)).await {
            Ok(cmd) => cmd,
            Err(_) => continue,
        };

        drop(tx); // Release lock before processing

        // Parse the command
        let parsed = match CommandParser::parse_max_split::<8, 128>(&command, 2) {
            Ok(p) => p,
            Err(_) => {
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                writer.write_error("Failed to parse command\r\n").await.unwrap();
                continue;
            }
        };

        // Process the command
        match parsed.name() {
            "ledon" => {
                let mut led = led_mutex.lock().await;
                led.set_low();
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                writer.write_success("LED turned ON\r\n").await.unwrap();
            }
            "ledoff" => {
                let mut led = led_mutex.lock().await;
                led.set_high();
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                writer.write_success("LED turned OFF\r\n").await.unwrap();
            }
            "toggle" => {
                let mut led = led_mutex.lock().await;
                led.toggle();
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                writer.write_success("LED toggled\r\n").await.unwrap();
            }
            "broadcast" => {
                if let Some(message) = parsed.arg(0) {
                    let mut sender = sender_mutex.lock().await;
                    let status = sender.send_async(&BROADCAST_ADDRESS, message.as_bytes()).await;
                    let mut tx = tx_mutex.lock().await;
                    let mut writer = TerminalWriter::new(&mut *tx, true);
                    use heapless::String;
                    use core::fmt::Write;
                    let mut msg = String::<64>::new();
                    write!(&mut msg, "Broadcast status: {:?}\r\n", status).ok();
                    writer.write_info(&msg).await.unwrap();
                } else {
                    let mut tx = tx_mutex.lock().await;
                    let mut writer = TerminalWriter::new(&mut *tx, true);
                    writer.write_error("Error: broadcast needs a message\r\n").await.unwrap();
                }
            }
            "send" => {
                if let (Some(mac_str), Some(message)) = (parsed.arg(0), parsed.arg(1)) {
                    match parse_mac(mac_str) {
                        Ok(mac) => {
                            let mut sender = sender_mutex.lock().await;
                            let status = sender.send_async(&mac, message.as_bytes()).await;
                            let mut tx = tx_mutex.lock().await;
                            let mut writer = TerminalWriter::new(&mut *tx, true);
                            use heapless::String;
                            use core::fmt::Write;
                            let mut msg = String::<128>::new();
                            write!(&mut msg, "Send to {:02X?} status: {:?}\r\n", mac, status).ok();
                            writer.write_info(&msg).await.unwrap();
                        }
                        Err(e) => {
                            let mut tx = tx_mutex.lock().await;
                            let mut writer = TerminalWriter::new(&mut *tx, true);
                            use heapless::String;
                            use core::fmt::Write;
                            let mut msg = String::<64>::new();
                            write!(&mut msg, "Error parsing MAC: {}\r\n", e).ok();
                            writer.write_error(&msg).await.unwrap();
                        }
                    }
                } else {
                    let mut tx = tx_mutex.lock().await;
                    let mut writer = TerminalWriter::new(&mut *tx, true);
                    writer.write_error("Error: send needs MAC and message\r\n").await.unwrap();
                }
            }
            "help" => {
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                writer.writeln("Available commands:\r").await.unwrap();
                writer.writeln("  ledon              - Turn LED ON\r").await.unwrap();
                writer.writeln("  ledoff             - Turn LED OFF\r").await.unwrap();
                writer.writeln("  toggle             - Toggle LED\r").await.unwrap();
                writer.writeln("  broadcast <msg>    - Send message to all peers\r").await.unwrap();
                writer.writeln("  send <mac> <msg>   - Send to specific peer\r").await.unwrap();
                writer.writeln("  help               - Show this message\r").await.unwrap();
            }
            _ => {
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                use heapless::String;
                use core::fmt::Write;
                let mut msg = String::<64>::new();
                write!(&mut msg, "Unknown command: '{}'\r\n", parsed.name()).ok();
                writer.write_error(&msg).await.unwrap();
                writer.writeln("Type 'help' for available commands\r").await.unwrap();
            }
        }
    }
}

/// Listener task for incoming ESP-NOW messages
#[embassy_executor::task]
async fn listener(
    mut receiver: EspNowReceiver<'static>,
    manager: &'static EspNowManager<'static>,
    tx_mutex: &'static Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>,
    redraw_signal: &'static Signal<NoopRawMutex, ()>,
) {
    loop {
        let r = receiver.receive_async().await;
        
        {
            let mut tx = tx_mutex.lock().await;
            let mut writer = TerminalWriter::new(&mut *tx, true);

            // Clear the current line and move cursor to start
            writer.clear_line().await.unwrap();
            
            // Print message with proper formatting
            writer.writeln("\r--- Received Message ---\r").await.unwrap();
            
            use heapless::String;
            use core::fmt::Write;
            let mut msg = String::<64>::new();
            write!(&mut msg, "From: {:02X?}\r\n", r.info.src_address).ok();
            writer.write_info(&msg).await.unwrap();
            
            let mut msg = String::<128>::new();
            write!(&mut msg, "Data: {}\r\n", 
                core::str::from_utf8(r.data()).unwrap_or("<invalid utf8>")).ok();
            writer.write_info(&msg).await.unwrap();
        }

        // Always try to add the peer - handle PeerExists gracefully
        if !manager.peer_exists(&r.info.src_address) {
            let result = manager.add_peer(PeerInfo {
                interface: esp_radio::esp_now::EspNowWifiInterface::Sta,
                peer_address: r.info.src_address,
                lmk: None,
                channel: None,
                encrypt: false,
            });
            
            if result.is_ok() {
                let mut tx = tx_mutex.lock().await;
                let mut writer = TerminalWriter::new(&mut *tx, true);
                use heapless::String;
                use core::fmt::Write;
                let mut msg = String::<64>::new();
                write!(&mut msg, "Added peer {:02X?}\r\n", r.info.src_address).ok();
                writer.write_success(&msg).await.unwrap();
            }
        }

        // Signal terminal to redraw prompt
        redraw_signal.signal(());
        
        // Small delay to ensure the message is processed
        Timer::after(Duration::from_millis(10)).await;
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    esp_println::logger::init_logger_from_env();
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // Initialize LED
    let led_pin = Output::new(peripherals.GPIO8, Level::High, esp_hal::gpio::OutputConfig::default());
    static LED_MUTEX: StaticCell<Mutex<NoopRawMutex, Output<'static>>> = StaticCell::new();
    let led_mutex = &*LED_MUTEX.init(Mutex::new(led_pin));

    // Initialize USB Serial JTAG
    let (rx, tx) = UsbSerialJtag::new(peripherals.USB_DEVICE)
        .into_async()
        .split();
    static TX_MUTEX: StaticCell<Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>> = StaticCell::new();
    let tx_mutex = &*TX_MUTEX.init(Mutex::new(tx));

    // Redraw signal for terminal
    static REDRAW_SIGNAL: StaticCell<Signal<NoopRawMutex, ()>> = StaticCell::new();
    let redraw_signal = &*REDRAW_SIGNAL.init(Signal::new());

    // Initialize ESP-NOW
    esp_alloc::heap_allocator!(size: 72 * 1024);

    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let esp_radio_ctrl = &*mk_static!(Controller<'static>, esp_radio::init().unwrap());
    let wifi = peripherals.WIFI;
    let (mut controller, interfaces) =
        esp_radio::wifi::new(&esp_radio_ctrl, wifi, Default::default()).unwrap();
    
    // Set mode before starting
    controller.set_mode(esp_radio::wifi::WifiMode::Sta).unwrap();
    controller.start().unwrap();
    controller.set_power_saving(esp_radio::wifi::PowerSaveMode::None).unwrap();
    
    // Small delay to ensure Wi-Fi is ready
    Timer::after(Duration::from_millis(100)).await;

    let esp_now = interfaces.esp_now;
    esp_now.set_channel(11).unwrap();
    
    // Get and print ESP-NOW version
    esp_println::println!("ESP-NOW version: {:?}", esp_now.version());

    let (manager, sender, receiver) = esp_now.split();
    let manager = &*mk_static!(EspNowManager<'static>, manager);
    let sender = &*mk_static!(Mutex<NoopRawMutex, EspNowSender<'static>>, Mutex::new(sender));

    // CRITICAL: Add broadcast address as a peer BEFORE spawning listener task
    esp_println::println!("Adding broadcast peer...");
    match manager.add_peer(PeerInfo {
        interface: esp_radio::esp_now::EspNowWifiInterface::Sta,
        peer_address: BROADCAST_ADDRESS,
        lmk: None,
        channel: None,
        encrypt: false,
    }) {
        Ok(()) => esp_println::println!("Broadcast peer added successfully"),
        Err(e) => esp_println::println!("Broadcast peer add failed: {:?} (may already exist)", e),
    }
    
    // Give the system more time to register the peer
    Timer::after(Duration::from_millis(200)).await;
    
    // Prime ESP-NOW reception with a dummy broadcast
    esp_println::println!("Priming ESP-NOW reception...");
    {
        let mut sender_lock = sender.lock().await;
        let _ = sender_lock.send_async(&BROADCAST_ADDRESS, b"PING").await;
    }
    Timer::after(Duration::from_millis(100)).await;
    esp_println::println!("ESP-NOW primed and ready to receive messages");

    // Spawn tasks
    spawner
        .spawn(terminal_task(rx, tx_mutex, led_mutex, sender, redraw_signal))
        .unwrap();
    spawner
        .spawn(listener(receiver, manager, tx_mutex, redraw_signal))
        .unwrap();

    loop {
        Timer::after(Duration::from_secs(10)).await;
    }
}