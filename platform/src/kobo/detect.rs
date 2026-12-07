//! Universal runtime Kobo hardware detection across Mark 6–11 devices.
//!
//! Reads `/mnt/onboard/.kobo/version` (model ID), `/bin/kobo_config.sh`
//! (codename), and `/sys/class/*` without external tools or per-device builds.

use crate::{DeviceProfile, DisplaySpec};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KoboGeneration {
    Mark6,
    Mark7,
    Mark8,
    Mark9,
    Mark10,
    Mark11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpdcFamily {
    /// NXP i.MX6 (`mxcfb` v1/v2) — Mark 6 & Mark 7.
    Imx6Mxcfb,
    /// Allwinner B300 (`sunxi` disp2 / eink2) — Mark 8 (Libra 2, Sage, Elipsa).
    SunxiB300,
    /// MediaTek (`mt8113t` / `hwtcon`) — Mark 9–11 (Clara 2E, Elipsa 2E, Clara BW/Colour, Libra Colour).
    MediatekHwtcon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchTransform {
    pub swap_xy: bool,
    pub mirror_x: bool,
    pub mirror_y: bool,
    pub raw_max_x: u32,
    pub raw_max_y: u32,
}

impl TouchTransform {
    /// Transform raw `/dev/input/event*` touchscreen coordinates into portrait
    /// screen pixel coordinates `(x, y)` with optional 180° left-handed flip.
    pub fn map_point(
        self,
        raw_x: i32,
        raw_y: i32,
        screen_w: u32,
        screen_h: u32,
        flipped_180: bool,
    ) -> (i32, i32) {
        let (rx, ry, max_x, max_y) = if self.swap_xy {
            (raw_y, raw_x, self.raw_max_y, self.raw_max_x)
        } else {
            (raw_x, raw_y, self.raw_max_x, self.raw_max_y)
        };

        let clamped_x = rx.clamp(0, max_x.max(1) as i32) as u64;
        let clamped_y = ry.clamp(0, max_y.max(1) as i32) as u64;

        let mut sx = ((clamped_x * screen_w as u64) / max_x.max(1) as u64) as i32;
        let mut sy = ((clamped_y * screen_h as u64) / max_y.max(1) as u64) as i32;

        if self.mirror_x {
            sx = (screen_w as i32 - 1) - sx;
        }
        if self.mirror_y {
            sy = (screen_h as i32 - 1) - sy;
        }
        if flipped_180 {
            sx = (screen_w as i32 - 1) - sx;
            sy = (screen_h as i32 - 1) - sy;
        }
        (
            sx.clamp(0, screen_w.saturating_sub(1) as i32),
            sy.clamp(0, screen_h.saturating_sub(1) as i32),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontlightDriver {
    /// Dual-channel ComfortLight PRO (separate white & amber sysfs brightness nodes).
    SysfsDualWhiteAmber {
        white_path: PathBuf,
        amber_path: PathBuf,
        max_value: u32,
    },
    /// Single-channel sysfs backlight node.
    SysfsSingle { path: PathBuf, max_value: u32 },
    /// Legacy `/dev/ntx_io` ioctl `241` frontlight control (Mark 6/7 fallback).
    NtxIo { device: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KoboHardwareInfo {
    pub model_id: u32,
    pub codename: String,
    pub model_name: String,
    pub generation: KoboGeneration,
    pub epdc: EpdcFamily,
    pub profile: DeviceProfile,
    pub display: DisplaySpec,
    pub is_kaleido3: bool,
    pub touch_transform: TouchTransform,
    pub frontlight: FrontlightDriver,
    pub battery_dir: Option<PathBuf>,
}

/// Detect the current Kobo hardware from `/` at runtime.
pub fn detect() -> Option<KoboHardwareInfo> {
    detect_from_root(Path::new("/"))
}

/// Detect Kobo hardware rooted at `root` (enables deterministic unit tests on
/// any host OS without touching `/mnt/onboard`).
pub fn detect_from_root(root: &Path) -> Option<KoboHardwareInfo> {
    let version_path = root.join("mnt/onboard/.kobo/version");
    let model_id = fs::read_to_string(&version_path)
        .ok()
        .and_then(|raw| parse_kobo_model_id(&raw));

    let codename = fs::read_to_string(root.join("bin/kobo_config.sh"))
        .ok()
        .and_then(|raw| parse_kobo_codename(&raw));

    let (model_id, resolved_codename) = match (model_id, codename) {
        (Some(id), Some(name)) => (id, name),
        (Some(id), None) => (id, codename_for_model_id(id).to_string()),
        (None, Some(name)) => (model_id_for_codename(&name)?, name),
        (None, None) => return None,
    };

    let mut info = lookup_model(model_id, &resolved_codename);
    info.frontlight = detect_frontlight_driver(root, info.generation);
    info.battery_dir = detect_battery_dir(root);
    Some(info)
}

/// Parse Kobo's `/mnt/onboard/.kobo/version` last CSV column (e.g.
/// `N428...,4.39.23027,...,00000000-0000-0000-0000-000000000390` -> `390`).
pub fn parse_kobo_model_id(version_contents: &str) -> Option<u32> {
    let last_field = version_contents.trim().rsplit(',').next()?.trim();
    let suffix = last_field.rsplit('-').next().unwrap_or(last_field);
    let digits = suffix.trim_start_matches('0');
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok()
}

pub fn parse_kobo_codename(script: &str) -> Option<String> {
    for line in script.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("echo ") {
            let clean = rest.trim().trim_matches(|c| c == '"' || c == '\'');
            if !clean.is_empty() && !clean.contains('$') {
                return Some(clean.to_string());
            }
        }
        if let Some(rest) = trimmed.strip_prefix("PRODUCT=") {
            let clean = rest.trim().trim_matches(|c| c == '"' || c == '\'');
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn codename_for_model_id(id: u32) -> &'static str {
    match id {
        371 => "alyssum",
        373 => "daylight",
        374 | 378 => "snow",
        376 => "nova",
        377 => "frost",
        382 => "luna",
        384 => "storm",
        387 => "europa",
        383 => "cadmus",
        388 => "io",
        386 => "goldfinch",
        389 => "condor",
        390 => "monza",
        391 => "spaBW",
        393 => "spaColour",
        _ => "kobo-generic",
    }
}

fn model_id_for_codename(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "alyssum" => Some(371),
        "daylight" => Some(373),
        "snow" => Some(374),
        "nova" => Some(376),
        "frost" => Some(377),
        "luna" => Some(382),
        "storm" => Some(384),
        "europa" => Some(387),
        "cadmus" => Some(383),
        "io" => Some(388),
        "goldfinch" => Some(386),
        "condor" => Some(389),
        "monza" => Some(390),
        "spabw" => Some(391),
        "spacolour" | "spacolor" => Some(393),
        _ => None,
    }
}

fn lookup_model(model_id: u32, codename: &str) -> KoboHardwareInfo {
    match model_id {
        // Mark 11: Kobo Libra Colour (monza) — MediaTek + Kaleido 3 + buttons
        390 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Libra Colour".into(),
            generation: KoboGeneration::Mark11,
            epdc: EpdcFamily::MediatekHwtcon,
            profile: DeviceProfile::LibraColour,
            display: DeviceProfile::LibraColour.spec(),
            is_kaleido3: true,
            touch_transform: TouchTransform {
                swap_xy: true,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1680,
                raw_max_y: 1264,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        // Mark 11: Kobo Clara Colour (spaColour) — MediaTek + Kaleido 3
        393 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Clara Colour".into(),
            generation: KoboGeneration::Mark11,
            epdc: EpdcFamily::MediatekHwtcon,
            profile: DeviceProfile::ClaraBw,
            display: DisplaySpec {
                width: 1072,
                height: 1448,
                dpi: 300,
                is_color: true,
                has_page_buttons: false,
                model_label: "Kobo Clara Colour",
            },
            is_kaleido3: true,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1072,
                raw_max_y: 1448,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        // Mark 11: Kobo Clara BW (spaBW) — MediaTek grayscale
        391 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Clara BW".into(),
            generation: KoboGeneration::Mark11,
            epdc: EpdcFamily::MediatekHwtcon,
            profile: DeviceProfile::ClaraBw,
            display: DeviceProfile::ClaraBw.spec(),
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1072,
                raw_max_y: 1448,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        // Mark 9/10: Kobo Clara 2E (goldfinch) / Elipsa 2E (condor) — MediaTek
        386 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Clara 2E".into(),
            generation: KoboGeneration::Mark9,
            epdc: EpdcFamily::MediatekHwtcon,
            profile: DeviceProfile::ClaraBw,
            display: DisplaySpec {
                width: 1072,
                height: 1448,
                dpi: 300,
                is_color: false,
                has_page_buttons: false,
                model_label: "Kobo Clara 2E",
            },
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1072,
                raw_max_y: 1448,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        389 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Elipsa 2E".into(),
            generation: KoboGeneration::Mark10,
            epdc: EpdcFamily::MediatekHwtcon,
            profile: DeviceProfile::Elipsa2e,
            display: DeviceProfile::Elipsa2e.spec(),
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: false,
                mirror_y: false,
                raw_max_x: 1404,
                raw_max_y: 1872,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        // Mark 8: Allwinner B300 (sunxi) — Libra 2 (io), Sage (cadmus), Elipsa (europa)
        388 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Libra 2".into(),
            generation: KoboGeneration::Mark8,
            epdc: EpdcFamily::SunxiB300,
            profile: DeviceProfile::Libra2,
            display: DeviceProfile::Libra2.spec(),
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: true,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1680,
                raw_max_y: 1264,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        383 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Sage".into(),
            generation: KoboGeneration::Mark8,
            epdc: EpdcFamily::SunxiB300,
            profile: DeviceProfile::Elipsa2e,
            display: DisplaySpec {
                width: 1440,
                height: 1920,
                dpi: 300,
                is_color: false,
                has_page_buttons: true,
                model_label: "Kobo Sage",
            },
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: true,
                mirror_x: false,
                mirror_y: true,
                raw_max_x: 1920,
                raw_max_y: 1440,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        387 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Elipsa".into(),
            generation: KoboGeneration::Mark8,
            epdc: EpdcFamily::SunxiB300,
            profile: DeviceProfile::Elipsa2e,
            display: DisplaySpec {
                width: 1404,
                height: 1872,
                dpi: 227,
                is_color: false,
                has_page_buttons: false,
                model_label: "Kobo Elipsa",
            },
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: false,
                mirror_y: false,
                raw_max_x: 1404,
                raw_max_y: 1872,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        // Mark 7: NXP i.MX6 — Clara HD (376), Forma (377), Libra H2O (384), Nia (382)
        384 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Libra H2O".into(),
            generation: KoboGeneration::Mark7,
            epdc: EpdcFamily::Imx6Mxcfb,
            profile: DeviceProfile::Libra2,
            display: DisplaySpec {
                width: 1264,
                height: 1680,
                dpi: 300,
                is_color: false,
                has_page_buttons: true,
                model_label: "Kobo Libra H2O",
            },
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: true,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1680,
                raw_max_y: 1264,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        377 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Forma".into(),
            generation: KoboGeneration::Mark7,
            epdc: EpdcFamily::Imx6Mxcfb,
            profile: DeviceProfile::Elipsa2e,
            display: DisplaySpec {
                width: 1440,
                height: 1920,
                dpi: 300,
                is_color: false,
                has_page_buttons: true,
                model_label: "Kobo Forma",
            },
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: true,
                mirror_x: false,
                mirror_y: true,
                raw_max_x: 1920,
                raw_max_y: 1440,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        376 => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: "Kobo Clara HD".into(),
            generation: KoboGeneration::Mark7,
            epdc: EpdcFamily::Imx6Mxcfb,
            profile: DeviceProfile::ClaraBw,
            display: DisplaySpec {
                width: 1072,
                height: 1448,
                dpi: 300,
                is_color: false,
                has_page_buttons: false,
                model_label: "Kobo Clara HD",
            },
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1072,
                raw_max_y: 1448,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
        // Mark 6/7 fallback (Glo HD, Aura ONE, Aura H2O Ed. 2, Nia, or future unknown models)
        _ => KoboHardwareInfo {
            model_id,
            codename: codename.into(),
            model_name: format!("Kobo ({codename})"),
            generation: if model_id >= 386 {
                KoboGeneration::Mark9
            } else if model_id >= 376 {
                KoboGeneration::Mark7
            } else {
                KoboGeneration::Mark6
            },
            epdc: if model_id >= 386 {
                EpdcFamily::MediatekHwtcon
            } else {
                EpdcFamily::Imx6Mxcfb
            },
            profile: DeviceProfile::ClaraBw,
            display: DeviceProfile::ClaraBw.spec(),
            is_kaleido3: false,
            touch_transform: TouchTransform {
                swap_xy: false,
                mirror_x: true,
                mirror_y: false,
                raw_max_x: 1072,
                raw_max_y: 1448,
            },
            frontlight: FrontlightDriver::NtxIo {
                device: PathBuf::from("/dev/ntx_io"),
            },
            battery_dir: None,
        },
    }
}

fn detect_frontlight_driver(root: &Path, _gen: KoboGeneration) -> FrontlightDriver {
    // 1. Check MediaTek / modern dual-channel white + amber LEDs
    let dual_pairs = [
        (
            "sys/class/backlight/mxc_msp430.0/actual_brightness",
            "sys/class/leds/aw99703-bl_FL1/brightness",
        ),
        (
            "sys/class/backlight/lm3630a_ledb/brightness",
            "sys/class/backlight/lm3630a_leda/brightness",
        ),
        (
            "sys/class/leds/fl_white/brightness",
            "sys/class/leds/fl_amber/brightness",
        ),
    ];
    for (white_rel, amber_rel) in dual_pairs {
        let wp = root.join(white_rel);
        let ap = root.join(amber_rel);
        if wp.exists() && ap.exists() {
            return FrontlightDriver::SysfsDualWhiteAmber {
                white_path: wp,
                amber_path: ap,
                max_value: 255,
            };
        }
    }

    // 2. Check standard single-channel sysfs backlight
    let single_candidates = [
        "sys/class/backlight/mxc_msp430.0/brightness",
        "sys/class/backlight/mxc_msp430_fl.0/brightness",
        "sys/class/backlight/backlight/brightness",
    ];
    for rel in single_candidates {
        let p = root.join(rel);
        if p.exists() {
            return FrontlightDriver::SysfsSingle {
                path: p,
                max_value: 100,
            };
        }
    }

    FrontlightDriver::NtxIo {
        device: root.join("dev/ntx_io"),
    }
}

fn detect_battery_dir(root: &Path) -> Option<PathBuf> {
    let base = root.join("sys/class/power_supply");
    let entries = fs::read_dir(&base).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.join("capacity").is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_kobo_version_csv_for_mark6_through_mark11() {
        let libra_colour =
            "N428412345678,4.1.15,4.39.23027,4.1.15,4.1.15,00000000-0000-0000-0000-000000000390";
        assert_eq!(parse_kobo_model_id(libra_colour), Some(390));

        let clara_bw = "N365...,4.39,00000000-0000-0000-0000-000000000391";
        assert_eq!(parse_kobo_model_id(clara_bw), Some(391));

        let libra_2 = "N418...,4.38,00000000-0000-0000-0000-000000000388";
        assert_eq!(parse_kobo_model_id(libra_2), Some(388));
    }

    #[test]
    fn detects_libra_colour_libra2_and_clara_hd_from_mock_sysroot() {
        let tmp = std::env::temp_dir().join("ruelle-kobo-detect-test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("mnt/onboard/.kobo")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/leds/fl_white")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/leds/fl_amber")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/power_supply/mc13892_bat")).unwrap();

        fs::write(
            tmp.join("mnt/onboard/.kobo/version"),
            "N428,4.39,00000000-0000-0000-0000-000000000390",
        )
        .unwrap();
        fs::write(tmp.join("sys/class/leds/fl_white/brightness"), "0").unwrap();
        fs::write(tmp.join("sys/class/leds/fl_amber/brightness"), "0").unwrap();
        fs::write(
            tmp.join("sys/class/power_supply/mc13892_bat/capacity"),
            "87\n",
        )
        .unwrap();

        let info = detect_from_root(&tmp).expect("detect libra colour");
        assert_eq!(info.model_name, "Kobo Libra Colour");
        assert_eq!(info.epdc, EpdcFamily::MediatekHwtcon);
        assert!(info.is_kaleido3);
        assert!(info.display.has_page_buttons);
        assert!(matches!(
            info.frontlight,
            FrontlightDriver::SysfsDualWhiteAmber { .. }
        ));
        assert!(info.battery_dir.is_some());

        // Switch mock to Libra 2 (Mark 8 sunxi)
        fs::write(
            tmp.join("mnt/onboard/.kobo/version"),
            "N418,4.38,00000000-0000-0000-0000-000000000388",
        )
        .unwrap();
        let l2 = detect_from_root(&tmp).expect("detect libra 2");
        assert_eq!(l2.epdc, EpdcFamily::SunxiB300);
        assert!(!l2.is_kaleido3);

        // Switch mock to Clara HD (Mark 7 i.MX6)
        fs::write(
            tmp.join("mnt/onboard/.kobo/version"),
            "N249,4.38,00000000-0000-0000-0000-000000000376",
        )
        .unwrap();
        let chd = detect_from_root(&tmp).expect("detect clara hd");
        assert_eq!(chd.epdc, EpdcFamily::Imx6Mxcfb);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn touch_transform_maps_and_flips_180_accurately() {
        let tf = TouchTransform {
            swap_xy: true,
            mirror_x: true,
            mirror_y: false,
            raw_max_x: 1680,
            raw_max_y: 1264,
        };
        let (x, y) = tf.map_point(0, 0, 1264, 1680, false);
        assert_eq!((x, y), (1263, 0));
        let (fx, fy) = tf.map_point(0, 0, 1264, 1680, true);
        assert_eq!((fx, fy), (0, 1679));
    }
}
