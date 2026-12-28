//! Argus EC probe: direct Embedded Controller RAM access through PawnIO's
//! signed LpcACPIEC module. Read-only by default; writes require --yes.

use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

const LOAD: u32 = (41394 << 16) | (0x821 << 2);
const EXECUTE: u32 = (41394 << 16) | (0x841 << 2);
const MODULE: &[u8] = include_bytes!("../modules/LpcACPIEC.bin");

const EC_DATA: u64 = 0x62;
const EC_SC: u64 = 0x66;
const EC_CMD_READ: u64 = 0x80;
const EC_CMD_WRITE: u64 = 0x81;

struct Ec {
    device: HANDLE,
    mutex: HANDLE,
}

impl Drop for Ec {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.mutex);
            let _ = CloseHandle(self.mutex);
            let _ = CloseHandle(self.device);
        }
    }
}

impl Ec {
    fn open() -> Result<Self, String> {
        let device = unsafe {
            CreateFileW(
                w!(r"\\?\GLOBALROOT\Device\PawnIO"),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| format!("open PawnIO device failed: {e}"))?;

        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                device,
                LOAD,
                Some(MODULE.as_ptr().cast()),
                MODULE.len() as u32,
                None,
                0,
                Some(&mut returned),
                None,
            )
        }
        .map_err(|e| {
            unsafe {
                let _ = CloseHandle(device);
            }
            format!("load LpcACPIEC module failed: {e}")
        })?;

        let mutex = unsafe { CreateMutexW(None, false, w!("Global\\Access_EC")) }
            .map_err(|e| format!("create Access_EC mutex failed: {e}"))?;
        let wait = unsafe { WaitForSingleObject(mutex, 2000) };
        if wait.0 != 0 {
            unsafe {
                let _ = CloseHandle(mutex);
                let _ = CloseHandle(device);
            }
            return Err(format!("lock Access_EC timed out (wait={})", wait.0));
        }
        Ok(Self { device, mutex })
    }

    fn call(&self, function: &[u8], input: &[u64], output: &mut [u64]) -> Result<(), String> {
        if function.len() >= 32 || input.len() > 2 || output.len() > 512 {
            return Err("invalid module call".into());
        }
        let mut request = [0u64; 8];
        let name =
            unsafe { std::slice::from_raw_parts_mut(request.as_mut_ptr().cast::<u8>(), 32) };
        name[..function.len()].copy_from_slice(function);
        request[4..4 + input.len()].copy_from_slice(input);
        let mut returned = 0u32;
        let result = unsafe {
            DeviceIoControl(
                self.device,
                EXECUTE,
                Some(request.as_ptr().cast()),
                (32 + input.len() * 8) as u32,
                (!output.is_empty()).then_some(output.as_mut_ptr().cast()),
                std::mem::size_of_val(output) as u32,
                Some(&mut returned),
                None,
            )
        };
        if result.is_ok() && returned as usize == std::mem::size_of_val(output) {
            Ok(())
        } else {
            Err(format!(
                "{} failed (returned={returned}, error={:?})",
                String::from_utf8_lossy(function),
                result.err()
            ))
        }
    }

    fn pio_read(&self, port: u64) -> Result<u8, String> {
        let mut out = [0u64];
        self.call(b"ioctl_pio_read", &[port], &mut out)?;
        Ok(out[0] as u8)
    }

    fn pio_write(&self, port: u64, value: u64) -> Result<(), String> {
        self.call(b"ioctl_pio_write", &[port, value], &mut [])
    }

    fn wait_ibf_clear(&self) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(250) {
            if self.pio_read(EC_SC)? & 0x02 == 0 {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err("EC input buffer timeout".into())
    }

    fn read_byte(&self, addr: u8) -> Result<u8, String> {
        self.wait_ibf_clear()?;
        self.pio_write(EC_SC, EC_CMD_READ)?;
        self.wait_ibf_clear()?;
        self.pio_write(EC_DATA, addr as u64)?;
        self.wait_ibf_clear()?;
        // The EC presents the value a few ms after IBF drops; OBF is not
        // reliable on this firmware (status returns to 0x00 with data ready).
        std::thread::sleep(Duration::from_millis(3));
        self.pio_read(EC_DATA)
    }

    fn write_byte(&self, addr: u8, value: u8) -> Result<(), String> {
        self.wait_ibf_clear()?;
        self.pio_write(EC_SC, EC_CMD_WRITE)?;
        self.wait_ibf_clear()?;
        self.pio_write(EC_DATA, addr as u64)?;
        self.wait_ibf_clear()?;
        self.pio_write(EC_DATA, value as u64)?;
        self.wait_ibf_clear()?;
        std::thread::sleep(Duration::from_millis(3));
        Ok(())
    }
}

fn parse_u8(s: &str) -> Result<u8, String> {
    let v = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        s.parse::<u64>()
    }
    .map_err(|_| format!("invalid number: {s}"))?;
    u8::try_from(v).map_err(|_| format!("out of range: {s}"))
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  argus-ec dump                 dump EC RAM 0x00..0xFF\n  argus-ec read <addr>          read one byte (e.g. 0xD0 or 208)\n  argus-ec write <addr> <val> --yes   write one byte\n\nRequires administrator privileges and the PawnIO driver."
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let run = || -> Result<(), String> {
        let ec = Ec::open()?;
        match args[0].as_str() {
            "dump" => {
                for row in 0..16u16 {
                    let base = row * 16;
                    let mut line = format!("{base:02X}:");
                    for col in 0..16u16 {
                        let addr = (base + col) as u8;
                        let value = ec.read_byte(addr)?;
                        line.push_str(&format!(" {value:02X}"));
                    }
                    println!("{line}");
                }
            }
            "read" => {
                let addr = parse_u8(args.get(1).map(String::as_str).unwrap_or(""))?;
                let value = ec.read_byte(addr)?;
                println!("0x{addr:02X} = 0x{value:02X} ({value})");
            }
            "write" => {
                if args.len() != 4 || args[3] != "--yes" {
                    return Err("write requires: write <addr> <val> --yes".into());
                }
                let addr = parse_u8(&args[1])?;
                let value = parse_u8(&args[2])?;
                ec.write_byte(addr, value)?;
                println!("wrote 0x{value:02X} to 0x{addr:02X}");
            }
            _ => usage(),
        }
        Ok(())
    };
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
