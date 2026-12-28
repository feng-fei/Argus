# argus-ec

Direct Embedded Controller access and Clevo EC controls for Argus on Clevo/Terrans Force laptops.

- EC RAM access uses the official signed `LpcACPIEC.bin` from PawnIO.Modules 0.2.12 through the PawnIO kernel driver (ports 0x62/0x66, `Global\Access_EC` mutex).
- High-level EC controls (power mode, fan mode, fan offset, white keyboard backlight) use the firmware's ACPI-WMI `CLEVO_GET` class, the same path HotkeyService uses.

## EC RAM map (verified on Terrans Force T1000 / T1000-CFL, EC RAM 0x00..0xFF)

| Addr | Meaning | Notes |
|---|---|---|
| 0x07 | CPU temperature (C) | Tracks ACPI thermal zone (63 -> 71 C under load) |
| 0xFC | Secondary CPU/package temperature (C) | 58..61 idle, 72 under load |
| 0xCE | CPU fan duty raw (0..255) | 0x47 = 28% |
| 0xCF | GPU fan duty raw (0..255) | 0x4C = 30% |
| 0xD0/0xD1 | CPU fan tach (big-endian u16) | RPM = 2156220 / raw |
| 0xD2/0xD3 | GPU fan tach (big-endian u16) | RPM = 2156220 / raw |
| 0xE0 | Fan mode state (observed) | 0x01 max, 0x02 MAX-Q, 0x03 auto; needs more probing |
| 0x52..0x56 | `GETAC` marker | battery block |
| 0x5E..0x62 | `LION` chemistry | battery block |

### Read protocol pitfalls

- Status/command port 0x66, data port 0x62; guard transactions with `Global\Access_EC`.
- Wait IBF (bit 1) clear before each write, write `0x80` to 0x66, wait IBF clear, write address to 0x62, wait IBF clear, wait ~3 ms, read 0x62.
- This firmware does **not** assert OBF (bit 0) when the result is ready; waiting for OBF=1 times out.
- The EC occasionally returns the stale data-port value `0x90` (or another glitch) under load. `argus-ec` votes over three reads and retries.

## Controls via CLEVO_GET WMI

`SystemControlFunction(Data = (subcommand << 24) | value)`:

| Subcommand | Function | Values |
|---|---|---|
| 25 (0x19) | Power mode | 0 quiet, 1 powersaving, 2 performance, 3 entertainment |
| 1 (0x01) | Fan mode | 0 auto, 1 max, 3 silent, 4 MAX-Q, 6 custom |
| 14 (0x0E) | Fan speed offset | round(percent * 255 / 100) |
| 24 (0x18) | Keyboard LED sleep timer | 0 = off, otherwise encoded |

Keyboard white backlight: `SetWhiteLedKB(Data = level)` and `GetWhiteLedKB()` (returns current level, observed 1).

Other CLEVO_GET setters used by HotkeyService: `SetCPUPerformance`, `SetCPUFANControl`, `SetFanDuty`, `SetFanAutoDuty`, `SetKBLED`, `SetWhiteLedKB`, `SetBrightnessLevel`, `SetTP`, `SetCamera`, `SetWLan`, `SetBT`, `SetAirplaneOsd`.

## Usage

```
argus-ec dump                       # raw EC RAM 0x00..0xFF
argus-ec read 0xD0
argus-ec write 0xCE 0x50 --yes      # raw write (use with care)
argus-ec status                     # decoded temps / fan duty / RPM / battery
argus-ec mode entertainment         # quiet|powersaving|performance|entertainment
argus-ec fan auto                   # auto|max|silent|maxq
argus-ec fan auto 20                # mode + offset percent
argus-ec fan-offset 20
argus-ec kb                         # read keyboard white backlight level
argus-ec kb 2                       # set level
```

Requires administrator privileges, the PawnIO driver/service, and Clevo `CLEVO_GET` WMI.

## Module provenance

`LpcACPIEC.bin` from PawnIO.Modules 0.2.12 release zip (signed, unmodified).
SHA-256: `c38fd116e7aff4d1fdb0a494e296be0a6708e5a22fc72f14587442fb7f8f7906`.
Source: PawnIO.Modules 0.2.12 `LpcACPIEC.p` (LGPL-2.1-or-later, see `crates/argus-service/vendor/pawnio/COPYING`).
