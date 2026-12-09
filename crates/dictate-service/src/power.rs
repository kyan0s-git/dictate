//! Power policy (design: power-efficient processing §1). Reads whether the
//! computer is on battery, and decides what the finalisation queue does
//! with the user's "On battery" setting.

use dictate_core::Profile;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource {
    Ac,
    Battery,
    /// Desktops, and any read that failed. Treated as on power.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PowerStatus {
    pub source: PowerSource,
    pub percent: Option<u8>,
}

impl PowerStatus {
    pub const UNKNOWN: Self = Self {
        source: PowerSource::Unknown,
        percent: None,
    };

    pub fn on_battery(&self) -> bool {
        self.source == PowerSource::Battery
    }
}

/// Setting `power_on_battery`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BatterySetting {
    #[default]
    Efficient,
    LowPower,
    Wait,
}

impl BatterySetting {
    pub const KEY: &'static str = "power_on_battery";

    /// Unknown or missing values mean the default.
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("low_power") => Self::LowPower,
            Some("wait") => Self::Wait,
            _ => Self::Efficient,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run(Profile),
    Wait,
}

/// What the queue does now. On power (or when the source is unknown) it
/// always runs at full, efficient speed.
pub fn decide(setting: BatterySetting, power: &PowerStatus) -> Decision {
    if !power.on_battery() {
        return Decision::Run(Profile::Efficient);
    }
    match setting {
        BatterySetting::Efficient => Decision::Run(Profile::Efficient),
        BatterySetting::LowPower => Decision::Run(Profile::LowPower),
        BatterySetting::Wait => Decision::Wait,
    }
}

/// The current power source. `DICTATE_FORCE_POWER=battery|ac` overrides it
/// in debug builds, to test the battery behaviours on a desktop.
pub fn read() -> PowerStatus {
    if cfg!(debug_assertions) {
        match std::env::var("DICTATE_FORCE_POWER").as_deref() {
            Ok("battery") => {
                return PowerStatus {
                    source: PowerSource::Battery,
                    percent: Some(50),
                }
            }
            Ok("ac") => {
                return PowerStatus {
                    source: PowerSource::Ac,
                    percent: None,
                }
            }
            _ => {}
        }
    }
    read_os()
}

#[cfg(target_os = "macos")]
fn read_os() -> PowerStatus {
    match std::process::Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output()
    {
        Ok(o) if o.status.success() => parse_pmset(&String::from_utf8_lossy(&o.stdout)),
        _ => PowerStatus::UNKNOWN,
    }
}

#[cfg(target_os = "linux")]
fn read_os() -> PowerStatus {
    read_sysfs(Path::new("/sys/class/power_supply"))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn read_os() -> PowerStatus {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS {
        ACLineStatus: 255,
        BatteryFlag: 255,
        BatteryLifePercent: 255,
        SystemStatusFlag: 0,
        BatteryLifeTime: 0,
        BatteryFullLifeTime: 0,
    };
    // SAFETY: `s` is a valid, writable SYSTEM_POWER_STATUS for the call.
    let ok = unsafe { GetSystemPowerStatus(&mut s) } != 0;
    // BatteryFlag 128: no system battery (a desktop).
    if !ok || s.BatteryFlag == 128 {
        return PowerStatus::UNKNOWN;
    }
    PowerStatus {
        source: match s.ACLineStatus {
            0 => PowerSource::Battery,
            1 => PowerSource::Ac,
            _ => PowerSource::Unknown,
        },
        percent: (s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn read_os() -> PowerStatus {
    PowerStatus::UNKNOWN
}

/// `pmset -g batt` output, e.g.
/// `Now drawing from 'Battery Power'` then
/// ` -InternalBattery-0 (id=…) 40%; discharging; 0:28 remaining present: true`.
pub fn parse_pmset(out: &str) -> PowerStatus {
    let source = if out.contains("'Battery Power'") {
        PowerSource::Battery
    } else if out.contains("'AC Power'") || out.contains("'UPS Power'") {
        PowerSource::Ac
    } else {
        PowerSource::Unknown
    };
    let percent = out.split('%').next().and_then(|head| {
        let digits: String = head
            .chars()
            .rev()
            .take_while(char::is_ascii_digit)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        digits.parse::<u8>().ok().filter(|p| *p <= 100)
    });
    PowerStatus {
        source,
        percent: if out.contains('%') { percent } else { None },
    }
}

/// Linux `/sys/class/power_supply`: any online mains (or USB-C) supply
/// means on power; otherwise a discharging battery means on battery.
pub fn read_sysfs(dir: &Path) -> PowerStatus {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return PowerStatus::UNKNOWN;
    };
    let read = |p: &Path, f: &str| {
        std::fs::read_to_string(p.join(f))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let mut mains_online = false;
    let mut saw_mains = false;
    let mut battery: Option<(String, Option<u8>)> = None;
    for e in rd.flatten() {
        let p = e.path();
        match read(&p, "type").as_str() {
            "Mains" | "USB" => {
                saw_mains = true;
                mains_online |= read(&p, "online") == "1";
            }
            "Battery" => {
                // Peripheral batteries (mice, headsets) are not the system's.
                if read(&p, "scope") == "Device" {
                    continue;
                }
                let pct = read(&p, "capacity").parse::<u8>().ok();
                battery.get_or_insert((read(&p, "status"), pct));
            }
            _ => {}
        }
    }
    let percent = battery.as_ref().and_then(|b| b.1);
    let source = match (&battery, mains_online) {
        (_, true) => PowerSource::Ac,
        (Some((status, _)), false) if status == "Discharging" => PowerSource::Battery,
        (Some(_), false) if saw_mains => PowerSource::Battery,
        (Some(_), false) => PowerSource::Ac,
        (None, false) => PowerSource::Unknown,
    };
    PowerStatus { source, percent }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(source: PowerSource) -> PowerStatus {
        PowerStatus {
            source,
            percent: None,
        }
    }

    #[test]
    fn decide_covers_every_setting_and_source() {
        use BatterySetting as S;
        use Decision::*;
        use PowerSource as P;
        for s in [S::Efficient, S::LowPower, S::Wait] {
            assert_eq!(decide(s, &st(P::Ac)), Run(Profile::Efficient));
            assert_eq!(decide(s, &st(P::Unknown)), Run(Profile::Efficient));
        }
        assert_eq!(
            decide(S::Efficient, &st(P::Battery)),
            Run(Profile::Efficient)
        );
        assert_eq!(decide(S::LowPower, &st(P::Battery)), Run(Profile::LowPower));
        assert_eq!(decide(S::Wait, &st(P::Battery)), Wait);
    }

    #[test]
    fn setting_parses_with_a_safe_default() {
        assert_eq!(BatterySetting::parse(Some("wait")), BatterySetting::Wait);
        assert_eq!(
            BatterySetting::parse(Some("low_power")),
            BatterySetting::LowPower
        );
        assert_eq!(
            BatterySetting::parse(Some("junk")),
            BatterySetting::Efficient
        );
        assert_eq!(BatterySetting::parse(None), BatterySetting::Efficient);
    }

    #[test]
    fn pmset_output_is_read() {
        let batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=4653155)\t40%; discharging; 0:28 remaining present: true\n";
        assert_eq!(
            parse_pmset(batt),
            PowerStatus {
                source: PowerSource::Battery,
                percent: Some(40)
            }
        );
        let ac = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=4653155)\t100%; charged; 0:00 remaining present: true\n";
        assert_eq!(
            parse_pmset(ac),
            PowerStatus {
                source: PowerSource::Ac,
                percent: Some(100)
            }
        );
        // A Mac mini: no battery line.
        assert_eq!(
            parse_pmset("Now drawing from 'AC Power'\n"),
            PowerStatus {
                source: PowerSource::Ac,
                percent: None
            }
        );
        assert_eq!(parse_pmset(""), PowerStatus::UNKNOWN);
    }

    fn supply(root: &Path, name: &str, files: &[(&str, &str)]) -> std::io::Result<()> {
        let d = root.join(name);
        std::fs::create_dir_all(&d)?;
        for (f, v) in files {
            std::fs::write(d.join(f), format!("{v}\n"))?;
        }
        Ok(())
    }

    #[test]
    fn sysfs_reads_mains_and_battery() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        supply(d.path(), "AC", &[("type", "Mains"), ("online", "0")])?;
        supply(
            d.path(),
            "BAT0",
            &[
                ("type", "Battery"),
                ("status", "Discharging"),
                ("capacity", "41"),
            ],
        )?;
        supply(
            d.path(),
            "hidpp_battery_0",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("status", "Charging"),
            ],
        )?;
        assert_eq!(
            read_sysfs(d.path()),
            PowerStatus {
                source: PowerSource::Battery,
                percent: Some(41)
            }
        );
        supply(d.path(), "AC", &[("type", "Mains"), ("online", "1")])?;
        assert_eq!(read_sysfs(d.path()).source, PowerSource::Ac);

        let empty = tempfile::tempdir()?;
        assert_eq!(read_sysfs(empty.path()), PowerStatus::UNKNOWN);
        assert_eq!(
            read_sysfs(&empty.path().join("missing")),
            PowerStatus::UNKNOWN
        );
        Ok(())
    }
}
