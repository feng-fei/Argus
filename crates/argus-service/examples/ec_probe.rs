//! Manual hardware probe for the service's Clevo EC module.
//! Build: cargo build -p argus-service --example ec_probe --release

use argus_core::hardware::ec::{EcFanMode, EcPowerMode};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("status") => match argus_service::ec::snapshot() {
            snapshot => println!("{snapshot:?}"),
        },
        Some("mode") => {
            let mode = match args.get(1).map(String::as_str) {
                Some("quiet") => EcPowerMode::Quiet,
                Some("powersaving") => EcPowerMode::PowerSaving,
                Some("performance") => EcPowerMode::Performance,
                Some("entertainment") => EcPowerMode::Entertainment,
                _ => {
                    eprintln!("mode quiet|powersaving|performance|entertainment");
                    std::process::exit(2);
                }
            };
            println!("{:?}", argus_service::ec::set_power_mode(mode));
        }
        Some("fan") => {
            let mode = match args.get(1).map(String::as_str) {
                Some("auto") => EcFanMode::Auto,
                Some("max") => EcFanMode::Max,
                Some("silent") => EcFanMode::Silent,
                Some("maxq") => EcFanMode::MaxQ,
                _ => {
                    eprintln!("fan auto|max|silent|maxq");
                    std::process::exit(2);
                }
            };
            println!("{:?}", argus_service::ec::set_fan_mode(mode));
            if let Some(offset) = args.get(2) {
                let percent: u8 = offset.parse().unwrap_or(0);
                println!("{:?}", argus_service::ec::set_fan_offset(percent));
            }
        }
        Some("fan-offset") => {
            let percent: u8 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            println!("{:?}", argus_service::ec::set_fan_offset(percent));
        }
        Some("kb") => {
            let level: u8 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
            println!("{:?}", argus_service::ec::set_kb_brightness(level));
        }
        _ => {
            eprintln!("usage: ec_probe [status|mode <m>|fan <m> [offset]|fan-offset <pct>|kb <level>]");
        }
    }
}
