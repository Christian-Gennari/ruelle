//! Real Linux ARMv7 Kobo platform backend (`spec/04-hardware.md`).

pub mod controls;
pub mod detect;
pub mod epdc;
pub mod input;

pub use controls::KoboControls;
pub use detect::{detect, detect_from_root, EpdcFamily, KoboGeneration, KoboHardwareInfo};
pub use epdc::KoboDisplay;
pub use input::KoboInput;
