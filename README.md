# TECH-ZONE Mabinay — Epson Waste Ink Pad Resetter

A small desktop app that reads and resets the **waste ink pad counter** of Epson
inkjet printers. When this counter reaches 100 % the printer stops and blinks its
lights ("the printer's ink pads are at the end of their service life"). This app
puts the counter back to 0, so the printer works again.

![Screenshot](docs/screenshot.png)

## Download

Go to **[Releases](../../releases/latest)** and download the file for your computer:

| Computer | File |
|---|---|
| Windows 10 / 11 | `TechZone-Pad-Resetter-windows-x86_64.exe` |
| Mac with Apple chip (M1, M2, M3, M4…) | `TechZone-Pad-Resetter-macos-apple-silicon.zip` |
| Mac with Intel chip | `TechZone-Pad-Resetter-macos-intel.zip` |
| Linux (64-bit) | `TechZone-Pad-Resetter-linux-x86_64.tar.gz` |

### First start

* **Windows:** double-click the `.exe`. If Windows shows "Windows protected your PC",
  click **More info → Run anyway** (the app isn't signed with a paid certificate).
* **Mac:** unzip, then **right-click the app → Open → Open**. If it is still blocked, open
  **System Settings → Privacy & Security** and click **Open Anyway**.
* **Linux:** unpack and run `./techzone-pad-resetter`. For USB printers your user must be
  in the `lp` group: `sudo usermod -aG lp $USER`, then log out and back in.

## How to use

1. **Choose your printer.** USB printers appear by themselves (press *Search for printers*
   after plugging in). For Wi-Fi printers press *Search* or type the printer's IP address.
   The *Practice printer* is pretend, so you can try every button safely first.
2. **Check the model and status.** The app asks the printer its model and picks the
   matching code set. The status line says *"Waste ink pad counter full"* when that is
   really the problem.
3. **Read counters**, then **Reset counters to 0**. A backup is saved first.
4. **Turn the printer off, wait 10 seconds, turn it on.**

If something goes wrong, **Safety backups → Put these values back** restores the old values.

## Supported printers

Common in the Philippines (shown first in the app):

| Model | Codes | Evidence |
|---|---|---|
| **L3250** (L3251, L3256, L3258, L3260, ET-2810/2811/2814 …) | 74,54 / 14 cells | Reset done on real L3250 and L3251 printers; stayed at 0 after restart |
| **L3210** (L3211, L3215, L3216, L3218, ET-2400 …) | 74,54 / 14 cells | Same group as L3250 in the public databases |
| **L5290** (L5296, L5298, ET-4800 …) | 74,54 / 14 cells | Same group as L3250 in the public databases |
| **L120** | 146,3 / 6 cells | Public database only (the % is an estimate) |
| **L121** | — | No published codes yet: use **Find my codes** |

Also: L1210/L1250, L3110/L3116/L1110, L3150/L3156, L5190, L4160/L4150, L4260, L360/L310/L220/L130/L365,
L380/L385, L405, L210, and you can add your own model with **Add my own model**.

**Find my codes** tries every known code set by *reading only* (nothing is changed), and
tells you which one your printer accepts.

**Temporary unlock** is for printers whose firmware refuses the normal reset: it sends
the printer's own "reset waste" service command using its serial number.

### Connections

| | USB cable | Wi-Fi / network |
|---|---|---|
| Windows | ✅ (built-in Windows USB printer support, no driver change) | ✅ |
| Linux | ✅ (`/dev/usb/lp*`) | ✅ |
| macOS | not yet | ✅ |

## How it works

The app talks to the printer's maintenance channel, the same way the Epson service
programs do:

* **USB:** IEEE 1284.4 ("D4") packet mode, channel `EPSON-CTRL` (socket 2), with the
  handshake used by the hardware-tested L3251 tool.
* **Wi-Fi:** the same commands carried inside SNMP requests (`1.3.6.1.4.1.1248.1.2.2.44.1.1.2.1…`).

Commands: `||` reads/writes one memory cell with the model's read key and write key,
`st` reads the status, `di` the model name, and `rw` is the temporary reset. Every write is
**read back and compared**, because some firmware answers "OK" without saving anything.

## ⚠ Before you reset

The counter exists because the sponge pads inside the printer really fill with waste
ink. Resetting the number does not empty them. Clean or replace the pads, or fit an
external waste-ink bottle, or ink may leak out under the printer.

## Credits

The model codes and the protocol details come from these open-source projects:

* [reinkpy](https://codeberg.org/atufi/reinkpy): the model database (keys and cells)
* [epson_print_conf](https://github.com/Ircama/epson_print_conf): model table, dividers, status format
* [epson-l3251-usb-reset / epson-usb](https://github.com/onur-kesim/epson-l3251-usb-reset): the USB handshake and real-printer test reports

This app is not made by, affiliated with or endorsed by Seiko Epson Corporation.
"Epson" is a trademark of Seiko Epson Corporation, used here only to say which printers
the app works with. Use at your own risk.

## Building from source

Install [Rust](https://rustup.rs), then:

```sh
cargo build --release
./target/release/techzone-pad-resetter
```

New downloads are built automatically for all systems when a version tag is pushed
(`git tag v1.0.1 && git push origin v1.0.1`).

## License

MIT, see [LICENSE](LICENSE).
