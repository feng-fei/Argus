# argus-ec

Direct Embedded Controller access for Argus on Clevo/Terrans Force laptops, using the
official signed `LpcACPIEC.bin` from PawnIO.Modules 0.2.12 through the PawnIO kernel driver.

## Protocol notes (verified on Terrans Force T1000 / T1000-CFL, EC RAM 0x00..0xFF)

- I/O ports: status/command `0x66`, data `0x62`; guarded by the global `Global\Access_EC` mutex.
- Read byte: wait IBF clear, write `0x80` to `0x66`, wait IBF clear, write address to `0x62`,
  wait IBF clear, wait ~3 ms, read `0x62`.
- On this firmware OBF (bit 0) is not asserted while the result is ready; status returns to
  `0x00` with the data on `0x62`. Waiting for OBF=1 times out, which was the initial pitfall.
- Write byte: same with command `0x81`, address, then value to `0x62`.
- `LpcACPIEC.bin` SHA-256: `c38fd116e7aff4d1fdb0a494e296be0a6708e5a22fc72f14587442fb7f8f7906`.

## Usage

```
argus-ec dump
argus-ec read 0xD0
argus-ec write 0xCE 0x50 --yes
```

Requires administrator privileges and the PawnIO driver/service.
