//! Kobo hardware controls: Frontlight + ComfortLight PRO warmth, battery
//! gauge, and kernel suspend-to-RAM (`/sys/power/state`).

use crate::kobo::detect::{FrontlightDriver, KoboHardwareInfo};
use crate::HardwareControls;
use std::fs::{self, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;

const NTX_IO_SET_FRONTLIGHT: libc::c_ulong = 241;

pub struct KoboControls {
    frontlight: FrontlightDriver,
    battery_dir: Option<PathBuf>,
    power_state_path: PathBuf,
    last_brightness: u8,
    last_warmth: u8,
}

impl KoboControls {
    pub fn from_info(info: &KoboHardwareInfo) -> Self {
        Self {
            frontlight: info.frontlight.clone(),
            battery_dir: info.battery_dir.clone(),
            power_state_path: PathBuf::from("/sys/power/state"),
            last_brightness: 0,
            last_warmth: 0,
        }
    }

    pub fn with_power_state_path(mut self, path: PathBuf) -> Self {
        self.power_state_path = path;
        self
    }

    /// Compute white + amber channel values for ComfortLight PRO dual LEDs.
    pub fn compute_dual_channels(brightness_pct: u8, warmth_pct: u8, max_val: u32) -> (u32, u32) {
        let b = (brightness_pct.min(100) as f32) / 100.0;
        let w = (warmth_pct.min(100) as f32) / 100.0;
        let total = b * max_val as f32;
        let amber = (total * w).round() as u32;
        let white = (total * (1.0 - w * 0.85)).round() as u32;
        (white.min(max_val), amber.min(max_val))
    }
}

impl HardwareControls for KoboControls {
    fn set_frontlight(&mut self, brightness_percent: u8, warmth_percent: u8) {
        self.last_brightness = brightness_percent.min(100);
        self.last_warmth = warmth_percent.min(100);

        match &self.frontlight {
            FrontlightDriver::SysfsDualWhiteAmber {
                white_path,
                amber_path,
                max_value,
            } => {
                let (w, a) =
                    Self::compute_dual_channels(self.last_brightness, self.last_warmth, *max_value);
                let _ = fs::write(white_path, format!("{w}\n"));
                let _ = fs::write(amber_path, format!("{a}\n"));
            }
            FrontlightDriver::SysfsSingle { path, max_value } => {
                let v = ((self.last_brightness as u32 * *max_value) / 100).min(*max_value);
                let _ = fs::write(path, format!("{v}\n"));
            }
            FrontlightDriver::NtxIo { device } => {
                if let Ok(file) = OpenOptions::new().read(true).write(true).open(device) {
                    let level = self.last_brightness as libc::c_int;
                    unsafe {
                        let _ = libc::ioctl(file.as_raw_fd(), NTX_IO_SET_FRONTLIGHT as _, level);
                    }
                }
            }
        }
    }

    fn battery_percent(&self) -> u8 {
        let Some(ref dir) = self.battery_dir else {
            return 100;
        };
        fs::read_to_string(dir.join("capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .unwrap_or(100)
            .min(100)
    }

    fn is_charging(&self) -> bool {
        let Some(ref dir) = self.battery_dir else {
            return false;
        };
        fs::read_to_string(dir.join("status"))
            .ok()
            .map(|s| s.trim().eq_ignore_ascii_case("charging"))
            .unwrap_or(false)
    }

    fn suspend(&mut self) {
        let saved_b = self.last_brightness;
        let saved_w = self.last_warmth;
        self.set_frontlight(0, 0);
        let _ = fs::write(&self.power_state_path, "mem\n");
        self.set_frontlight(saved_b, saved_w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kobo::detect::detect_from_root;

    #[test]
    fn frontlight_battery_and_suspend_write_expected_sysfs_nodes() {
        let tmp = std::env::temp_dir().join("ruelle-kobo-controls-test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("mnt/onboard/.kobo")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/leds/fl_white")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/leds/fl_amber")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/power_supply/bat")).unwrap();

        fs::write(
            tmp.join("mnt/onboard/.kobo/version"),
            "N428,4.39,00000000-0000-0000-0000-000000000390",
        )
        .unwrap();
        fs::write(tmp.join("sys/class/leds/fl_white/brightness"), "0").unwrap();
        fs::write(tmp.join("sys/class/leds/fl_amber/brightness"), "0").unwrap();
        fs::write(tmp.join("sys/class/power_supply/bat/capacity"), "73\n").unwrap();
        fs::write(tmp.join("sys/class/power_supply/bat/status"), "Charging\n").unwrap();
        let pstate = tmp.join("power_state");

        let info = detect_from_root(&tmp).unwrap();
        let mut ctrl = KoboControls::from_info(&info).with_power_state_path(pstate.clone());
        ctrl.set_frontlight(50, 40);

        let w: u32 = fs::read_to_string(tmp.join("sys/class/leds/fl_white/brightness"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let a: u32 = fs::read_to_string(tmp.join("sys/class/leds/fl_amber/brightness"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(w > 0 && a > 0);
        assert_eq!(ctrl.battery_percent(), 73);
        assert!(ctrl.is_charging());

        ctrl.suspend();
        assert_eq!(fs::read_to_string(&pstate).unwrap().trim(), "mem");
        let _ = fs::remove_dir_all(&tmp);
    }
}
