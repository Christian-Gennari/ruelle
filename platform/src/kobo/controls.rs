//! Kobo hardware controls: Frontlight + ComfortLight PRO warmth, battery
//! gauge, and kernel suspend-to-RAM (`/sys/power/state`).

use crate::kobo::detect::{EpdcFamily, FrontlightDriver, KoboHardwareInfo};
use crate::HardwareControls;
use std::fs::{self, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::time::Duration;

const NTX_IO_SET_FRONTLIGHT: libc::c_ulong = 241;

pub struct KoboControls {
    frontlight: FrontlightDriver,
    battery_dir: Option<PathBuf>,
    power_state_path: PathBuf,
    state_extended_path: PathBuf,
    suspend_settle: Duration,
    /// MediaTek kernels hang, and the Kobo then restarts, when they suspend
    /// with a charger or computer connected. KOReader has the same guard.
    hangs_on_external_power: bool,
    last_brightness: u8,
    last_warmth: u8,
    led_root: PathBuf,
    led_lit: Option<bool>,
}

/// Power/charging LED knobs, in the order KOReader probes them. The boot
/// firmware leaves the LED blinking; Nickel turns it off at startup and
/// lights it only while charging.
const INDICATOR_LEDS: [&str; 3] = ["LED", "GLED", "bd71828-green-led"];

impl KoboControls {
    pub fn from_info(info: &KoboHardwareInfo) -> Self {
        Self {
            frontlight: info.frontlight.clone(),
            battery_dir: info.battery_dir.clone(),
            power_state_path: PathBuf::from("/sys/power/state"),
            state_extended_path: PathBuf::from("/sys/power/state-extended"),
            // Kobo kernels need the extended state set and a short pause
            // before `mem`, or suspend fails or wakes straight back up (the
            // same sequence Nickel and KOReader use).
            suspend_settle: Duration::from_secs(2),
            hangs_on_external_power: info.epdc == EpdcFamily::MediatekHwtcon,
            last_brightness: 0,
            last_warmth: 0,
            led_root: PathBuf::from("/sys/class/leds"),
            led_lit: None,
        }
    }

    pub fn with_led_root(mut self, path: PathBuf) -> Self {
        self.led_root = path;
        self
    }

    /// Sets the power LED like Nickel: lit while charging and not full,
    /// otherwise off. Writing `brightness` also stops the blink the boot
    /// firmware leaves running. Only writes when the state changes, or after
    /// [`Self::forget_indicator_led`].
    pub fn update_indicator_led(&mut self) {
        let lit = self.is_charging() && self.battery_percent() < 100;
        if self.led_lit == Some(lit) {
            return;
        }
        let Some(knob) = INDICATOR_LEDS
            .iter()
            .map(|name| self.led_root.join(name).join("brightness"))
            .find(|p| p.exists())
        else {
            self.led_lit = Some(lit);
            return;
        };
        if fs::write(&knob, if lit { "1\n" } else { "0\n" }).is_ok() {
            self.led_lit = Some(lit);
        }
    }

    /// Suspend may change the LED behind Ruelle's back; write it again next time.
    pub fn forget_indicator_led(&mut self) {
        self.led_lit = None;
    }

    pub fn with_power_state_path(mut self, path: PathBuf) -> Self {
        self.power_state_path = path;
        self
    }

    pub fn with_state_extended_path(mut self, path: PathBuf) -> Self {
        self.state_extended_path = path;
        self
    }

    pub fn with_suspend_settle(mut self, settle: Duration) -> Self {
        self.suspend_settle = settle;
        self
    }

    fn battery_status(&self) -> Option<String> {
        let dir = self.battery_dir.as_ref()?;
        let status = fs::read_to_string(dir.join("status")).ok()?;
        Some(status.trim().to_ascii_lowercase())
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
            FrontlightDriver::SysfsBrightnessAndMixer {
                brightness_path,
                brightness_max,
                mixer_path,
                mixer_min,
                mixer_max,
                mixer_inverted,
            } => {
                let b =
                    ((self.last_brightness as u32 * *brightness_max) / 100).min(*brightness_max);
                let _ = fs::write(brightness_path, format!("{b}\n"));

                let span = mixer_max.saturating_sub(*mixer_min);
                let pct = if *mixer_inverted {
                    100u32.saturating_sub(self.last_warmth as u32)
                } else {
                    self.last_warmth as u32
                };
                let mixer_val =
                    (*mixer_min + (pct * span + 50) / 100).clamp(*mixer_min, *mixer_max);
                let _ = fs::write(mixer_path, format!("{mixer_val}\n"));
            }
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
        self.battery_status().as_deref() == Some("charging")
    }

    fn can_suspend(&self) -> bool {
        // A full battery on the cable reports "Full" or "Not charging".
        !self.hangs_on_external_power
            || self
                .battery_status()
                .is_none_or(|status| status == "discharging")
    }

    fn suspend(&mut self) -> Result<(), String> {
        let saved_b = self.last_brightness;
        let saved_w = self.last_warmth;
        self.set_frontlight(0, 0);
        let extended = self.state_extended_path.exists();
        if extended {
            let _ = fs::write(&self.state_extended_path, "1\n");
        }
        std::thread::sleep(self.suspend_settle);
        // SAFETY: sync(2) takes no arguments and cannot fail.
        unsafe { libc::sync() };
        // Checked last: the cable may have been connected during the pause.
        let result = if self.can_suspend() {
            fs::write(&self.power_state_path, "mem\n").map_err(|e| format!("suspend refused: {e}"))
        } else {
            Err("not suspending on external power".into())
        };
        if extended {
            let _ = fs::write(&self.state_extended_path, "0\n");
        }
        self.set_frontlight(saved_b, saved_w);
        self.forget_indicator_led();
        self.update_indicator_led();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kobo::detect::detect_from_root;

    #[test]
    fn indicator_led_is_off_unless_charging_and_not_full() {
        let tmp = std::env::temp_dir().join("ruelle-kobo-led-test");
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.as_path();
        fs::create_dir_all(root.join("mnt/onboard/.kobo")).unwrap();
        fs::write(
            root.join("mnt/onboard/.kobo/version"),
            "N428,4.39,00000000-0000-0000-0000-000000000390",
        )
        .unwrap();
        let bat = root.join("sys/class/power_supply/bat");
        fs::create_dir_all(&bat).unwrap();
        fs::write(bat.join("capacity"), "73\n").unwrap();
        fs::write(bat.join("status"), "Discharging\n").unwrap();
        let led = root.join("sys/class/leds/GLED");
        fs::create_dir_all(&led).unwrap();
        fs::write(led.join("brightness"), "255\n").unwrap();
        let info = detect_from_root(root).unwrap();
        let mut ctrl = KoboControls::from_info(&info).with_led_root(root.join("sys/class/leds"));
        let read = || fs::read_to_string(led.join("brightness")).unwrap();

        ctrl.update_indicator_led();
        assert_eq!(read(), "0\n", "blink left by the boot firmware is stopped");

        fs::write(bat.join("status"), "Charging\n").unwrap();
        ctrl.update_indicator_led();
        assert_eq!(read(), "1\n");

        fs::write(bat.join("capacity"), "100\n").unwrap();
        ctrl.update_indicator_led();
        assert_eq!(read(), "0\n", "off once full");
    }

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
        let pext = tmp.join("power_state_extended");
        fs::write(&pext, "0\n").unwrap();
        let mut ctrl = KoboControls::from_info(&info)
            .with_power_state_path(pstate.clone())
            .with_state_extended_path(pext.clone())
            .with_suspend_settle(Duration::ZERO);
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

        fs::write(
            tmp.join("sys/class/power_supply/bat/status"),
            "Discharging\n",
        )
        .unwrap();
        assert!(ctrl.suspend().is_ok());
        assert_eq!(fs::read_to_string(&pstate).unwrap().trim(), "mem");
        // The extended state is set for the suspend and cleared after waking.
        assert_eq!(fs::read_to_string(&pext).unwrap().trim(), "0");
        // Frontlight is restored after waking.
        let w_after: u32 = fs::read_to_string(tmp.join("sys/class/leds/fl_white/brightness"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(w_after, w);

        // A refused suspend (unwritable state node) is reported, not ignored.
        let mut refused = KoboControls::from_info(&info)
            .with_power_state_path(tmp.join("missing-dir/state"))
            .with_state_extended_path(tmp.join("missing-dir/state-extended"))
            .with_suspend_settle(Duration::ZERO);
        assert!(refused.suspend().is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mediatek_kobos_never_suspend_on_external_power() {
        let tmp = std::env::temp_dir().join("ruelle-kobo-suspend-power-test");
        for (model, mediatek) in [("395", true), ("388", false)] {
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(tmp.join("mnt/onboard/.kobo")).unwrap();
            fs::write(
                tmp.join("mnt/onboard/.kobo/version"),
                format!("N000,4.46,00000000-0000-0000-0000-000000000{model}"),
            )
            .unwrap();
            let mut info = detect_from_root(&tmp).unwrap();
            assert_eq!(info.epdc == EpdcFamily::MediatekHwtcon, mediatek);
            info.battery_dir = Some(tmp.clone());
            let state = tmp.join("state");
            let mut ctrl = KoboControls::from_info(&info)
                .with_power_state_path(state.clone())
                .with_state_extended_path(tmp.join("missing-dir/state-extended"))
                .with_suspend_settle(Duration::ZERO);
            for (status, powered) in [
                ("Discharging", false),
                ("Charging", true),
                ("Full", true),
                ("Not charging", true),
            ] {
                fs::write(tmp.join("status"), format!("{status}\n")).unwrap();
                let _ = fs::remove_file(&state);
                let sleeps = !(mediatek && powered);
                assert_eq!(ctrl.can_suspend(), sleeps, "{model} {status}");
                assert_eq!(ctrl.suspend().is_ok(), sleeps, "{model} {status}");
                assert_eq!(state.exists(), sleeps, "{model} {status}");
            }
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn frontlight_brightness_and_inverted_mixer_writes_expected_values() {
        let tmp = std::env::temp_dir().join("ruelle-kobo-controls-mixer-test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("mnt/onboard/.kobo")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/backlight/mxc_msp430.0")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/backlight/lm3630a_led")).unwrap();

        fs::write(
            tmp.join("mnt/onboard/.kobo/version"),
            "P365532003628,4.9.77,4.46.23836,4.9.77,4.9.77,00000000-0000-0000-0000-000000000395",
        )
        .unwrap();
        fs::write(tmp.join("sys/class/backlight/mxc_msp430.0/brightness"), "0").unwrap();
        fs::write(
            tmp.join("sys/class/backlight/mxc_msp430.0/max_brightness"),
            "100",
        )
        .unwrap();
        fs::write(tmp.join("sys/class/backlight/lm3630a_led/color"), "10").unwrap();

        let info = detect_from_root(&tmp).unwrap();
        assert!(matches!(
            info.frontlight,
            FrontlightDriver::SysfsBrightnessAndMixer { .. }
        ));
        let mut ctrl = KoboControls::from_info(&info);
        ctrl.set_frontlight(65, 80);

        assert_eq!(
            fs::read_to_string(tmp.join("sys/class/backlight/mxc_msp430.0/brightness"))
                .unwrap()
                .trim(),
            "65"
        );
        // Inverted 0..10 mixer: 80% warmth -> (100-80)=20% -> 2
        assert_eq!(
            fs::read_to_string(tmp.join("sys/class/backlight/lm3630a_led/color"))
                .unwrap()
                .trim(),
            "2"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}
