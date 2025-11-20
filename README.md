# ESP32-C3 ESP-NOW to USB Gateway

This project turns an ESP32-C3 SuperMini board into a versatile ESP-NOW to USB gateway. It allows you to monitor ESP-NOW traffic and send messages directly from your computer via an interactive serial terminal.

This gateway is built using Rust with the `esp-hal` and `embassy` framework. It features an interactive command-line interface provided by the `nostd-interactive-terminal` crate.

## Features

- **Interactive Terminal:** A user-friendly command-line interface over USB Serial JTAG for sending and receiving ESP-NOW messages.
- **ESP-NOW Gateway:** Bridge your computer to an ESP-NOW network.
- **Peer Discovery:** Automatically discovers and adds new ESP-NOW peers.
- **Direct & Broadcast Messaging:** Send messages to specific devices or broadcast to all.
- **Status LED:** The onboard LED indicates the board's status.

## Hardware Requirements

- **ESP32-C3 SuperMini:** Or any similar ESP32-C3 board.
- **USB Cable:** For power and serial communication.

## Getting Started

### 1. Build and Flash the Gateway

First, clone the repository and build the firmware:

```bash
git clone <repository-url>
cd esp32-c3-supermini-esp-now-gateway
cargo espflash flash --monitor
```

This will compile the project, flash it to your ESP32-C3, and open a serial monitor.

### 2. Using the Interactive Terminal

Once flashed, the gateway will start an interactive terminal over the USB serial connection. You can use any serial terminal program (like `minicom`, `putty`, or the VSCode Serial Monitor) to connect to it.

The terminal provides the following commands:

- `ledon`: Turn the onboard LED ON.
- `ledoff`: Turn the onboard LED OFF.
- `toggle`: Toggle the LED's state.
- `broadcast <msg>`: Send a message to all devices on the ESP-NOW network.
- `send <mac> <msg>`: Send a message to a specific device. The MAC address should be in the format `XX:XX:XX:XX:XX:XX`.
- `help`: Show the list of available commands.

When the gateway receives an ESP-NOW message, it will print it to the terminal, including the sender's MAC address and the data. It will also automatically add the sender to its peer list, so you can easily send messages back to it.

## Example: ESP-NOW Lightbulb

The `examples` directory contains a project for an ESP-NOW controlled lightbulb using an SK6812 RGBW LED strip.

### Lightbulb Functionality

- **Hardware:** An ESP32-C3 board with an SK6812 RGBW LED strip connected to `GPIO4`.
- **Startup:** On power-up, the lightbulb broadcasts a `LEDSTRIP_READY` message to announce its presence. The gateway will see this message and print the lightbulb's MAC address.
- **Commands:** The lightbulb accepts the following commands as pipe-separated strings:
    - `on`: Turn the lightbulb on.
    - `off`: Turn the lightbulb off.
    - `r|g|b|w`: Set the color (e.g., `255|0|0|0` for red).
    - `brightness|n`: Set the brightness (0-100).

### Controlling the Lightbulb with the Gateway

1. **Flash the Lightbulb Example:**
   ```bash
   cargo espflash flash --example esp_now_lightbulb --monitor
   ```

2. **Discover the Lightbulb:**
   - Power on the lightbulb.
   - In the gateway's terminal, you will see a message like this:
     ```
     --- Received Message ---
     From: [12, 34, 56, 78, 9A, BC]
     Data: LEDSTRIP_READY
     ```
   - The gateway has now discovered the lightbulb and its MAC address (`12:34:56:78:9A:BC`).

3. **Send Commands:**
   - Use the `send` command in the gateway's terminal to control the lightbulb.

   - **Turn it on (red):**
     ```
     > send 12:34:56:78:9A:BC 255|0|0|0
     ```

   - **Set brightness to 50%:**
     ```
     > send 12:34:56:78:9A:BC brightness|50
     ```

   - **Turn it off:**
     ```
     > send 12:34:56:78:9A:BC off
     ```

The lightbulb will send back an `OK` message on success, which will be displayed in the gateway's terminal.

## Project Structure

- `src/bin/main.rs`: The main application logic for the gateway.
- `examples/esp_now_lightbulb.rs`: The source code for the example lightbulb client.
- `Cargo.toml`: The project's dependencies and configuration.
- `rust-toolchain.toml`: Specifies the Rust toolchain version.
