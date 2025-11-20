//! ESP-NOW LED Strip Client
//! 
//! A simple client device that:
//! - Advertises itself on power-on
//! - Listens for commands to control an SK6812 RGBW LED strip
//! 
//! Commands format (separated by |):
//! - "on"           - Turn LEDs on (white)
//! - "off"          - Turn LEDs off
//! - "r|g|b|w"      - Set color (0-255 for each channel)
//! - "brightness|n" - Set brightness (0-100)
//!
//! Connect SK6812 RGBW LED strip to GPIO4

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_sync::{blocking_mutex::raw::NoopRawMutex, mutex::Mutex, signal::Signal};
use embassy_time::{Duration, Timer};
use esp_hal::{
    Async,
    clock::CpuClock,
    efuse::Efuse,
    gpio::Level,
    interrupt::software::SoftwareInterruptControl,
    rmt::{PulseCode, Rmt, Tx, TxChannelConfig, TxChannelCreator},
    time::Rate,
    timer::timg::TimerGroup,
};
use esp_radio::{
    esp_now::{BROADCAST_ADDRESS, EspNowManager, EspNowReceiver, EspNowSender, PeerInfo},
    Controller,
};
use static_cell::StaticCell;
use esp_backtrace as _;

extern crate alloc;

esp_bootloader_esp_idf::esp_app_desc!();

// LED timing constants for SK6812
const T0H: u16 = 40;
const T0L: u16 = 85;
const T1H: u16 = 80;
const T1L: u16 = 45;
const NUM_LEDS: usize = 5; // Adjust based on your strip

// Helper macro
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

/// LED state
#[derive(Clone, Copy)]
struct LedState {
    r: u8,
    g: u8,
    b: u8,
    w: u8,
    brightness: u8, // 0-100
    on: bool,
}

impl Default for LedState {
    fn default() -> Self {
        Self {
            r: 0,
            g: 0,
            b: 0,
            w: 0,
            brightness: 50,
            on: false,
        }
    }
}

impl LedState {
    fn apply_brightness(&self, value: u8) -> u8 {
        ((value as u16 * self.brightness as u16) / 100) as u8
    }

    fn get_effective_colors(&self) -> (u8, u8, u8, u8) {
        if !self.on {
            return (0, 0, 0, 0);
        }
        (
            self.apply_brightness(self.r),
            self.apply_brightness(self.g),
            self.apply_brightness(self.b),
            self.apply_brightness(self.w),
        )
    }
}

fn create_led_bits(r: u8, g: u8, b: u8, w: u8) -> [PulseCode; 34] {
    let mut data = [PulseCode::new(Level::Low, 0, Level::Low, 0); 34];
    let bytes = [g, r, b, w];

    let mut idx = 0;
    for byte in bytes {
        for bit in (0..8).rev() {
            data[idx] = if (byte & (1 << bit)) != 0 {
                PulseCode::new(Level::High, T1H, Level::Low, T1L)
            } else {
                PulseCode::new(Level::High, T0H, Level::Low, T0L)
            };
            idx += 1;
        }
    }
    // Reset pulse (>50us low)
    data[32] = PulseCode::new(Level::Low, 800, Level::Low, 0);
    // End marker required by new RMT API
    data[33] = PulseCode::end_marker();
    data
}

/// Parse command string
fn parse_command(cmd: &str, state: &mut LedState) -> Result<(), &'static str> {
    let parts: heapless::Vec<&str, 4> = cmd.split('|').collect();
    
    if parts.is_empty() {
        return Err("Empty command");
    }

    match parts[0] {
        "on" => {
            state.on = true;
            // Default to white if no color set
            if state.r == 0 && state.g == 0 && state.b == 0 && state.w == 0 {
                state.w = 255;
            }
            Ok(())
        }
        "off" => {
            state.on = false;
            Ok(())
        }
        "brightness" => {
            if parts.len() < 2 {
                return Err("brightness needs value");
            }
            let brightness = parts[1].parse::<u8>().map_err(|_| "Invalid brightness")?;
            if brightness > 100 {
                return Err("Brightness must be 0-100");
            }
            state.brightness = brightness;
            Ok(())
        }
        _ => {
            // Try to parse as r|g|b|w color command
            if parts.len() >= 4 {
                state.r = parts[0].parse::<u8>().map_err(|_| "Invalid R value")?;
                state.g = parts[1].parse::<u8>().map_err(|_| "Invalid G value")?;
                state.b = parts[2].parse::<u8>().map_err(|_| "Invalid B value")?;
                state.w = parts[3].parse::<u8>().map_err(|_| "Invalid W value")?;
                state.on = true; // Turn on when setting color
                Ok(())
            } else {
                Err("Unknown command")
            }
        }
    }
}

/// LED control task
#[embassy_executor::task]
async fn led_controller(
    mut channel: esp_hal::rmt::Channel<'static, esp_hal::Async, esp_hal::rmt::Tx>,
    update_signal: &'static Signal<NoopRawMutex, LedState>,
) {
    let mut state = LedState::default();

    loop {
        // Wait for state update
        state = update_signal.wait().await;

        let (r, g, b, w) = state.get_effective_colors();
        
        // Update all LEDs
        for _ in 0..NUM_LEDS {
            let data = create_led_bits(r, g, b, w);
            channel.transmit(&data).await.unwrap();
        }
    }
}

/// ESP-NOW listener task
#[embassy_executor::task]
async fn esp_now_listener(
    mut receiver: EspNowReceiver<'static>,
    manager: &'static EspNowManager<'static>,
    sender_mutex: &'static Mutex<NoopRawMutex, EspNowSender<'static>>,
    state_mutex: &'static Mutex<NoopRawMutex, LedState>,
    update_signal: &'static Signal<NoopRawMutex, LedState>,
) {
    esp_println::println!("ESP-NOW listener task started, waiting for messages...");
    
    loop {
        esp_println::println!("Waiting for ESP-NOW message...");
        let r = receiver.receive_async().await;
        esp_println::println!("Message received!");
        
        // Add peer if not exists
        if !manager.peer_exists(&r.info.src_address) {
            manager
                .add_peer(PeerInfo {
                    interface: esp_radio::esp_now::EspNowWifiInterface::Sta,
                    peer_address: r.info.src_address,
                    lmk: None,
                    channel: None,
                    encrypt: false,
                })
                .ok();
            
            esp_println::println!("Added peer: {:02X?}", r.info.src_address);
        }

        // Parse message
        if let Ok(cmd_str) = core::str::from_utf8(r.data()) {
            esp_println::println!("Received: {}", cmd_str);
            
            let mut state = state_mutex.lock().await;
            match parse_command(cmd_str, &mut *state) {
                Ok(()) => {
                    esp_println::println!("Command OK - on:{} r:{} g:{} b:{} w:{} brightness:{}", 
                        state.on, state.r, state.g, state.b, state.w, state.brightness);
                    
                    // Signal LED controller to update
                    update_signal.signal(*state);
                    
                    // Send acknowledgment
                    let mut sender = sender_mutex.lock().await;
                    sender.send_async(&r.info.src_address, b"OK").await.ok();
                }
                Err(e) => {
                    esp_println::println!("Command error: {}", e);
                    
                    // Send error response
                    let mut sender = sender_mutex.lock().await;
                    sender.send_async(&r.info.src_address, e.as_bytes()).await.ok();
                }
            }
        }
    }
}

/// Advertisement task - broadcasts presence on startup
#[embassy_executor::task]
async fn advertiser(
    sender_mutex: &'static Mutex<NoopRawMutex, EspNowSender<'static>>,
    manager: &'static EspNowManager<'static>,
) {
    // Wait a bit for system to stabilize
    Timer::after(Duration::from_secs(2)).await;
    
    // Add broadcast address as a peer
    if !manager.peer_exists(&BROADCAST_ADDRESS) {
        esp_println::println!("Adding broadcast peer...");
        manager
            .add_peer(PeerInfo {
                interface: esp_radio::esp_now::EspNowWifiInterface::Sta,
                peer_address: BROADCAST_ADDRESS,
                lmk: None,
                channel: None,
                encrypt: false,
            })
            .ok();
    }
    
    esp_println::println!("Broadcasting presence...");
    
    // Broadcast 3 times to ensure delivery
    for i in 0..3 {
        let mut sender = sender_mutex.lock().await;
        let result = sender.send_async(&BROADCAST_ADDRESS, b"LEDSTRIP_READY").await;
        esp_println::println!("Broadcast attempt {} - status: {:?}", i + 1, result);
        drop(sender);
        Timer::after(Duration::from_millis(500)).await;
    }
    
    esp_println::println!("Advertisement complete");
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    esp_println::logger::init_logger_from_env();
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_println::println!("=== ESP-NOW LED Strip Client ===");
    esp_println::println!("Commands: on, off, r|g|b|w, brightness|n");

    // Initialize RMT for LED strip
    let freq = Rate::from_mhz(80);
    let rmt = Rmt::new(peripherals.RMT, freq).unwrap().into_async();
    let channel = rmt
        .channel0
        .configure_tx(
            peripherals.GPIO4,
            TxChannelConfig::default().with_clk_divider(1),
        )
        .unwrap();

    // Initialize ESP-NOW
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
    controller.set_power_saving(esp_radio::wifi::PowerSaveMode::None).unwrap();

    let esp_now = interfaces.esp_now;
    esp_now.set_channel(11).unwrap();

    // Get and print MAC address
    let mac = Efuse::read_base_mac_address();
    esp_println::println!("Device MAC address: {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);

    let (manager, sender, receiver) = esp_now.split();
    let manager = &*mk_static!(EspNowManager<'static>, manager);
    let sender = &*mk_static!(Mutex<NoopRawMutex, EspNowSender<'static>>, Mutex::new(sender));

    // LED state
    static STATE_MUTEX: StaticCell<Mutex<NoopRawMutex, LedState>> = StaticCell::new();
    let state_mutex = &*STATE_MUTEX.init(Mutex::new(LedState::default()));

    // Update signal
    static UPDATE_SIGNAL: StaticCell<Signal<NoopRawMutex, LedState>> = StaticCell::new();
    let update_signal = &*UPDATE_SIGNAL.init(Signal::new());

    // Spawn tasks
    spawner.spawn(led_controller(channel, update_signal)).unwrap();
    spawner.spawn(esp_now_listener(receiver, manager, sender, state_mutex, update_signal)).unwrap();
    spawner.spawn(advertiser(sender, manager)).unwrap();

    esp_println::println!("Client ready!");

    // Keep alive
    loop {
        Timer::after(Duration::from_secs(60)).await;
    }
}