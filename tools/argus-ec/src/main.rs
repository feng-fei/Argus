//! argus-ec: Clevo EC probe and controls for Argus.
//!
//! Direct EC RAM access goes through PawnIO's signed LpcACPIEC module
//! (ports 0x62/0x66). High-level EC controls (power mode, fan mode, white
//! keyboard backlight) use the firmware's ACPI-WMI CLEVO_GET class, which is
//! the same path the original HotkeyService uses.

use std::time::{Duration, Instant};
use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoSetProxyBlanket,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_GENERIC_FLAG_TYPE,
};

const LOAD: u32 = (41394 << 16) | (0x821 << 2);
const EXECUTE: u32 = (41394 << 16) | (0x841 << 2);
const MODULE: &[u8] = include_bytes!("../../../crates/argus-service/vendor/pawnio/LpcACPIEC.bin");

const EC_DATA: u64 = 0x62;
const EC_SC: u64 = 0x66;
const EC_CMD_READ: u64 = 0x80;
const EC_CMD_WRITE: u64 = 0x81;

const INSTANCE_PATH: &str = "CLEVO_GET.InstanceName=\"ACPI\\\\PNP0C14\\\\0_0\"";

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
        while start.elapsed() < Duration::from_millis(150) {
            if self.pio_read(EC_SC)? & 0x02 == 0 {
                return Ok(());
            }
        }
        Err("EC input buffer timeout".into())
    }

    fn read_once(&self, addr: u8) -> Result<u8, String> {
        self.wait_ibf_clear()?;
        self.pio_write(EC_SC, EC_CMD_READ)?;
        self.wait_ibf_clear()?;
        self.pio_write(EC_DATA, addr as u64)?;
        self.wait_ibf_clear()?;
        std::thread::sleep(Duration::from_millis(3));
        self.pio_read(EC_DATA)
    }

    /// Majority vote over three reads; retries when a transaction glitches
    /// (the EC sometimes returns the stale data port value 0x90 under load).
    fn read_byte(&self, addr: u8) -> Result<u8, String> {
        for _ in 0..8 {
            let a = self.read_once(addr);
            let b = self.read_once(addr);
            let c = self.read_once(addr);
            if let (Ok(a), Ok(b)) = (a, b) {
                if a == b {
                    return Ok(a);
                }
                if let Ok(c) = c {
                    if b == c {
                        return Ok(b);
                    }
                    if a == c {
                        return Ok(a);
                    }
                }
            }
        }
        Err(format!("EC read failed at 0x{addr:02X}"))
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

    fn dump(&self) -> Result<[u8; 256], String> {
        let mut out = [0u8; 256];
        for (addr, slot) in out.iter_mut().enumerate() {
            *slot = self.read_byte(addr as u8)?;
        }
        Ok(out)
    }
}

struct Wmi {
    services: IWbemServices,
    class: IWbemClassObject,
}

impl Wmi {
    fn open() -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            );
            let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WMI locator: {e}"))?;
            let services = locator
                .ConnectServer(
                    &BSTR::from("ROOT\\WMI"),
                    &BSTR::from(""),
                    &BSTR::from(""),
                    &BSTR::from(""),
                    0,
                    &BSTR::from(""),
                    None,
                )
                .map_err(|e| format!("WMI connect: {e}"))?;
            let _ = CoSetProxyBlanket(
                &services,
                10,
                0,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );
            let mut class: Option<IWbemClassObject> = None;
            services
                .GetObject(
                    &BSTR::from("CLEVO_GET"),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None,
                    Some(&mut class),
                    None,
                )
                .map_err(|e| format!("WMI get CLEVO_GET: {e}"))?;
            let class = class.ok_or("CLEVO_GET class not found")?;
            Ok(Self { services, class })
        }
    }

    /// Invoke a CLEVO_GET method. When `data` is Some it is passed in the
    /// `Data` parameter; the result is the numeric `Data` / `Data1` output.
    fn invoke(&self, method: &str, data: Option<u32>, out_prop: &str) -> Result<Option<u32>, String> {
        unsafe {
            let name = BSTR::from(method);
            let mut in_sig: Option<IWbemClassObject> = None;
            let mut out_sig: Option<IWbemClassObject> = None;
            self.class
                .GetMethod(&name, 0, &mut in_sig, &mut out_sig)
                .map_err(|e| format!("WMI {method} signature: {e}"))?;

            let in_params = match in_sig {
                Some(sig) => {
                    let params = sig
                        .SpawnInstance(0)
                        .map_err(|e| format!("WMI {method} params: {e}"))?;
                    if let Some(value) = data {
                        params
                            .Put(&BSTR::from("Data"), 0, &VARIANT::from(value as i32), 0)
                            .map_err(|e| format!("WMI {method} set Data: {e}"))?;
                    }
                    Some(params)
                }
                None => None,
            };

            let path = BSTR::from(INSTANCE_PATH);
            let mut out_params: Option<IWbemClassObject> = None;
            self.services
                .ExecMethod(
                    &path,
                    &name,
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None,
                    in_params.as_ref(),
                    Some(&mut out_params),
                    None,
                )
                .map_err(|e| format!("WMI {method} ExecMethod: {e}"))?;
            let Some(out_params) = out_params else {
                return Ok(None);
            };
            let mut value = VARIANT::default();
            out_params
                .Get(&BSTR::from(out_prop), 0, &mut value, None, None)
                .map_err(|e| format!("WMI {method} read {out_prop}: {e}"))?;
            if let Ok(v) = i32::try_from(&value) { return Ok(Some(v as u32)); }
            if let Ok(v) = u32::try_from(&value) { return Ok(Some(v)); }
            if let Ok(v) = i16::try_from(&value) { return Ok(Some(v as u32)); }
            if let Ok(v) = u16::try_from(&value) { return Ok(Some(v as u32)); }
            if let Ok(v) = i64::try_from(&value) { return Ok(Some(v as u32)); }
            if let Ok(v) = u64::try_from(&value) { return Ok(Some(v as u32)); }
            Err(format!("WMI {method} {out_prop}: unsupported variant vt={:?}", value.vt()))
        }
    }

    fn system_control(&self, subcommand: u8, value: u32) -> Result<Option<u32>, String> {
        let data = ((subcommand as u32) << 24) | (value & 0x00FF_FFFF);
        self.invoke("SystemControlFunction", Some(data), "Data1")
    }

    fn power_mode(&self, mode: &str) -> Result<Option<u32>, String> {
        let code = match mode {
            "quiet" => 0,
            "powersaving" => 1,
            "performance" => 2,
            "entertainment" => 3,
            _ => return Err("mode must be quiet|powersaving|performance|entertainment".into()),
        };
        self.system_control(25, code)
    }

    fn fan_mode(&self, mode: &str) -> Result<Option<u32>, String> {
        let code = match mode {
            "auto" => 0,
            "max" => 1,
            "silent" => 3,
            "maxq" => 4,
            _ => return Err("fan mode must be auto|max|silent|maxq".into()),
        };
        self.system_control(1, code)
    }

    fn fan_offset(&self, percent: u32) -> Result<Option<u32>, String> {
        if percent > 100 {
            return Err("fan offset must be 0..100".into());
        }
        let raw = ((percent as f64) * 255.0 / 100.0).round() as u32;
        self.system_control(14, raw)
    }

    fn kb_brightness(&self, value: Option<u32>) -> Result<Option<u32>, String> {
        match value {
            Some(level) => self.invoke("SetWhiteLedKB", Some(level), "Data1"),
            None => self.invoke("GetWhiteLedKB", None, "Data"),
        }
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

fn fmt_hex(bytes: &[u8]) -> String {
    let mut s = String::new();
    for (i, b) in bytes.iter().enumerate() {
        if i % 16 == 0 {
            if i > 0 {
                s.push('\n');
            }
            s.push_str(&format!("{:02X}:", i));
        }
        s.push_str(&format!(" {b:02X}"));
    }
    s
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  argus-ec dump\n  argus-ec read <addr>\n  argus-ec write <addr> <val> --yes\n  argus-ec status\n  argus-ec mode <quiet|powersaving|performance|entertainment>\n  argus-ec fan <auto|max|silent|maxq> [offset%]\n  argus-ec kb [brightness]\n\nRequires administrator privileges, PawnIO driver and Clevo CLEVO_GET WMI."
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let result = || -> Result<(), String> {
        match args[0].as_str() {
            "dump" => {
                let ec = Ec::open()?;
                let data = ec.dump()?;
                println!("{}", fmt_hex(&data));
            }
            "read" => {
                let ec = Ec::open()?;
                let addr = parse_u8(args.get(1).map(String::as_str).unwrap_or(""))?;
                let value = ec.read_byte(addr)?;
                println!("0x{addr:02X} = 0x{value:02X} ({value})");
            }
            "write" => {
                if args.len() != 4 || args[3] != "--yes" {
                    return Err("write requires: write <addr> <val> --yes".into());
                }
                let ec = Ec::open()?;
                let addr = parse_u8(&args[1])?;
                let value = parse_u8(&args[2])?;
                ec.write_byte(addr, value)?;
                println!("wrote 0x{value:02X} to 0x{addr:02X}");
            }
            "status" => {
                let ec = Ec::open()?;
                let data = ec.dump()?;
                let cpu_temp = data[0x07];
                let temp2 = data[0xFC];
                let cpu_duty = data[0xCE] as f64 * 100.0 / 255.0;
                let gpu_duty = data[0xCF] as f64 * 100.0 / 255.0;
                let cpu_tach = u16::from_be_bytes([data[0xD0], data[0xD1]])
                    .max(1) as f64;
                let gpu_tach = u16::from_be_bytes([data[0xD2], data[0xD3]])
                    .max(1) as f64;
                let cpu_rpm = (2156220.0 / cpu_tach).round() as u32;
                let gpu_rpm = (2156220.0 / gpu_tach).round() as u32;
                let battery: String = data[0x52..0x57].iter().map(|&b| b as char).collect();
                let chemistry: String = data[0x5E..0x63].iter().map(|&b| b as char).collect();
                println!("CPU temp (0x07): {cpu_temp} C, EC temp2 (0xFC): {temp2} C");
                println!("CPU fan: {cpu_rpm} RPM, duty {cpu_duty:.0}% (0xCE=0x{:02X})", data[0xCE]);
                println!("GPU fan: {gpu_rpm} RPM, duty {gpu_duty:.0}% (0xCF=0x{:02X})", data[0xCF]);
                println!("Fan mode byte (0xE0): 0x{:02X} (0xE1=0x{:02X})", data[0xE0], data[0xE1]);
                println!("Battery: {battery} / {chemistry}");
            }
            "mode" => {
                let wmi = Wmi::open()?;
                let mode = args.get(1).map(String::as_str).unwrap_or("");
                let result = wmi.power_mode(mode)?;
                println!("power mode {mode} -> {}", result.map_or("ok".into(), |v| v.to_string()));
            }
            "fan" => {
                let wmi = Wmi::open()?;
                let mode = args.get(1).map(String::as_str).unwrap_or("");
                let result = wmi.fan_mode(mode)?;
                println!("fan mode {mode} -> {}", result.map_or("ok".into(), |v| v.to_string()));
                if let Some(offset) = args.get(2) {
                    let percent: u32 = offset.parse().map_err(|_| "invalid offset")?;
                    let result = wmi.fan_offset(percent)?;
                    println!("fan offset {percent}% -> {}", result.map_or("ok".into(), |v| v.to_string()));
                }
            }
            "fan-offset" => {
                let wmi = Wmi::open()?;
                let percent: u32 = args.get(1).ok_or("missing offset")?.parse().map_err(|_| "invalid offset")?;
                let result = wmi.fan_offset(percent)?;
                println!("fan offset {percent}% -> {}", result.map_or("ok".into(), |v| v.to_string()));
            }
            "kb" => {
                let wmi = Wmi::open()?;
                if let Some(level) = args.get(1) {
                    let level: u32 = level.parse().map_err(|_| "invalid brightness")?;
                    let result = wmi.kb_brightness(Some(level))?;
                    println!("kb brightness {level} -> {}", result.map_or("ok".into(), |v| v.to_string()));
                } else {
                    let result = wmi.kb_brightness(None)?;
                    println!("kb brightness = {}", result.map_or("unavailable".into(), |v| v.to_string()));
                }
            }
            _ => usage(),
        }
        Ok(())
    };
    if let Err(error) = result() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
