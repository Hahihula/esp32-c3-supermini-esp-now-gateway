#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_sync::{blocking_mutex::raw::NoopRawMutex, mutex::Mutex, signal::Signal};
use embassy_time::{Duration, Timer};
use esp_hal::{
    Async,
    gpio::{Level, Output},
    interrupt::software::SoftwareInterruptControl,
    timer::timg::TimerGroup,
    usb_serial_jtag::{UsbSerialJtag, UsbSerialJtagRx, UsbSerialJtagTx},
};
use heapless::{String, Vec};
use static_cell::StaticCell;

// Import the panic handler
use esp_backtrace as _;

extern crate alloc;

// This creates a default app-descriptor required by the esp-idf bootloader.
esp_bootloader_esp_idf::esp_app_desc!();

// A smaller buffer for our commands
const CMD_BUFFER_SIZE: usize = 64;

// === MODIFIED: Command Processor Task ===
// It now takes a Mutex to share the tx handle.
#[embassy_executor::task]
async fn command_processor(
    signal: &'static Signal<NoopRawMutex, String<CMD_BUFFER_SIZE>>,
    led_mutex: &'static Mutex<NoopRawMutex, Output<'static>>,
    tx_mutex: &'static Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>,
) {
    use core::fmt::Write;

    let help_message = "--- Commands ---\r\nledon - Turn LED ON\r\nledoff - Turn LED OFF\r\ntoggle - Toggle LED\r\n";

    // Lock the mutex to get access to the tx handle
    {
        let mut tx = tx_mutex.lock().await;
        writeln!(tx, "{}Ready.", help_message).unwrap();
        embedded_io_async::Write::flush(&mut *tx).await.unwrap();
    } // Lock is released here

    loop {
        let command = signal.wait().await;
        signal.reset();

        let mut led = led_mutex.lock().await;
        let mut tx = tx_mutex.lock().await;

        match command.trim() {
            "ledon" => {
                led.set_low();
                writeln!(tx, "OK: LED is ON.\r\n").unwrap();
            }
            "ledoff" => {
                led.set_high();
                writeln!(tx, "OK: LED is OFF.\r\n").unwrap();
            }
            "toggle" => {
                led.toggle();
                writeln!(tx, "OK: LED toggled.\r\n").unwrap();
            }
            _ => {
                writeln!(tx, "Error: Unknown command '{}'.\r\n", command.trim()).unwrap();
                writeln!(tx, "{}", help_message).unwrap();
            }
        }
        embedded_io_async::Write::flush(&mut *tx).await.unwrap();
    }
}

// === MODIFIED: Reader Task ===
// It also takes the Mutex for the tx handle.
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
            
            // Lock the mutex for any write operation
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
                byte if byte.is_ascii_graphic() => {
                    if cmd_buf.push(byte).is_ok() {
                        embedded_io_async::Write::write_all(&mut *tx, &[byte]).await.unwrap();
                    } else {
                        embedded_io_async::Write::write_all(&mut *tx, b"\r\nError: Command too long.\r\n").await.unwrap();
                        cmd_buf.clear();
                    }
                }
                _ => {}
            }
        }
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    esp_println::println!("Init!");
    esp_println::logger::init_logger_from_env();
    let peripherals = esp_hal::init(esp_hal::Config::default());

    let led_pin = Output::new(peripherals.GPIO8, Level::High, esp_hal::gpio::OutputConfig::default());
    static LED_MUTEX: StaticCell<Mutex<NoopRawMutex, Output<'static>>> = StaticCell::new();
    let led_mutex = &*LED_MUTEX.init(Mutex::new(led_pin));

    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let (rx, tx) = UsbSerialJtag::new(peripherals.USB_DEVICE)
        .into_async()
        .split();

    // === NEW: Create a Mutex to share the tx handle ===
    static TX_MUTEX: StaticCell<Mutex<NoopRawMutex, UsbSerialJtagTx<'static, Async>>> = StaticCell::new();
    let tx_mutex = &*TX_MUTEX.init(Mutex::new(tx));

    static SIGNAL: StaticCell<Signal<NoopRawMutex, String<CMD_BUFFER_SIZE>>> = StaticCell::new();
    let signal = &*SIGNAL.init(Signal::new());

    // === SPAWN TASKS WITH THE SHARED RESOURCES ===
    spawner.spawn(reader(rx, signal, tx_mutex)).unwrap();
    spawner.spawn(command_processor(signal, led_mutex, tx_mutex)).unwrap();

    loop {
        Timer::after(Duration::from_secs(10)).await;
    }
}