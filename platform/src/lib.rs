//! Hardware abstraction traits shared between real Kobo hardware and the
//! local Simulated E-Ink Backend (`ruelle-sim`).

pub mod kobo;

use serde::{Deserialize, Serialize};

/// Canonical Kobo device profiles supported by the simulator and hardware table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceProfile {
    ClaraBw,
    Libra2,
    LibraColour,
    Elipsa2e,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySpec {
    pub width: u32,
    pub height: u32,
    pub dpi: u16,
    pub is_color: bool,
    pub has_page_buttons: bool,
    /// Whether the panel has a warm (amber) frontlight channel. Real Kobo
    /// detection refines this from the detected frontlight driver.
    pub has_warmth: bool,
    pub model_label: &'static str,
}

impl DeviceProfile {
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "clara-bw" | "clarabw" => Some(Self::ClaraBw),
            "libra-2" | "libra2" => Some(Self::Libra2),
            "libra-colour" | "libra-color" | "libracolour" => Some(Self::LibraColour),
            "elipsa-2e" | "elipsa2e" => Some(Self::Elipsa2e),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::ClaraBw => "clara-bw",
            Self::Libra2 => "libra-2",
            Self::LibraColour => "libra-colour",
            Self::Elipsa2e => "elipsa-2e",
        }
    }

    pub fn spec(self) -> DisplaySpec {
        match self {
            Self::ClaraBw => DisplaySpec {
                width: 1072,
                height: 1448,
                dpi: 300,
                is_color: false,
                has_page_buttons: false,
                has_warmth: true,
                model_label: "Kobo Clara BW",
            },
            Self::Libra2 => DisplaySpec {
                width: 1264,
                height: 1680,
                dpi: 300,
                is_color: false,
                has_page_buttons: true,
                has_warmth: true,
                model_label: "Kobo Libra 2",
            },
            Self::LibraColour => DisplaySpec {
                width: 1264,
                height: 1680,
                dpi: 300,
                is_color: true,
                has_page_buttons: true,
                has_warmth: true,
                model_label: "Kobo Libra Colour",
            },
            Self::Elipsa2e => DisplaySpec {
                width: 1404,
                height: 1872,
                dpi: 227,
                is_color: false,
                has_page_buttons: false,
                has_warmth: true,
                model_label: "Kobo Elipsa 2E",
            },
        }
    }
}

/// Logical e-ink refresh intent mapped to each Kobo EPDC generation's waveform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    /// Fast monochrome update (A2 / DU): active drag handles and sliders.
    FastMono,
    /// Grayscale / color partial update (GC16 partial): page turns, sheets.
    Partial,
    /// Flashing full clear (GC16 / GL16 / GCC16): chapter breaks, wake, ghosting clear.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x as i32
            && py >= self.y as i32
            && px < (self.x + self.width) as i32
            && py < (self.y + self.height) as i32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareButton {
    PageNext,
    PagePrev,
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    TouchDown { x: i32, y: i32 },
    TouchMove { x: i32, y: i32 },
    TouchUp { x: i32, y: i32 },
    ButtonPress(HardwareButton),
    KeyChar(char),
    CoverClosed,
    CoverOpened,
}

/// RGBA8888 framebuffer surface backed by either real Kobo EPDC or `ruelle-sim`.
pub trait Display {
    fn spec(&self) -> DisplaySpec;
    fn pixels_mut(&mut self) -> &mut [u8];
    fn flush(&mut self, rect: Rect, mode: RefreshMode);
    /// The next frames are light text on black. Panels with waveforms for
    /// black pages use them, so the background neither greys nor ghosts.
    fn set_dark(&mut self, _dark: bool) {}
}

pub trait HardwareControls {
    fn set_frontlight(&mut self, brightness_pct: u8, warmth_pct: u8);
    fn battery_percent(&self) -> u8;
    fn is_charging(&self) -> bool;
    /// False while a suspend would hang the hardware.
    fn can_suspend(&self) -> bool {
        true
    }
    /// Suspend to RAM. Returns once the device is awake again, or `Err` when
    /// the kernel refused to suspend (for example a pending wakeup event).
    fn suspend(&mut self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_profiles_parse_and_have_valid_specs() {
        for slug in ["clara-bw", "libra-2", "libra-colour", "elipsa-2e"] {
            let p = DeviceProfile::from_slug(slug).expect("known profile");
            let spec = p.spec();
            assert!(spec.width >= 1072);
            assert!(spec.height >= 1448);
            assert!(spec.dpi >= 227);
        }
        assert!(DeviceProfile::LibraColour.spec().is_color);
        assert!(!DeviceProfile::ClaraBw.spec().is_color);
    }

    #[test]
    fn rect_hit_testing() {
        let r = Rect {
            x: 100,
            y: 200,
            width: 50,
            height: 40,
        };
        assert!(r.contains(100, 200));
        assert!(r.contains(149, 239));
        assert!(!r.contains(150, 200));
        assert!(!r.contains(99, 200));
    }
}
