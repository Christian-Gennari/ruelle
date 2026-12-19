//! Linux `/dev/input/event*` touchscreen, physical page-turn button, power
//! button, and magnetic sleep-cover Hall sensor decoder for Kobo devices.

use crate::kobo::detect::TouchTransform;
use crate::{HardwareButton, InputEvent};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_SW: u16 = 0x05;

pub const SYN_REPORT: u16 = 0;
pub const SYN_MT_REPORT: u16 = 2;

pub const KEY_PAGEUP: u16 = 104;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_POWER: u16 = 116;
pub const KEY_SLEEP: u16 = 142;
pub const KEY_WAKEUP: u16 = 143;
pub const KEY_F23: u16 = 193;
pub const KEY_F24: u16 = 194;
pub const BTN_TOUCH: u16 = 330;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const ABS_MT_PRESSURE: u16 = 0x3A;

pub const SW_LID: u16 = 0x00;

/// Platform-independent raw evdev event tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawEvdevEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

/// Stateful multitouch (Type A + Type B) & hardware button decoder.
pub struct InputDecoder {
    transform: TouchTransform,
    screen_w: u32,
    screen_h: u32,
    flipped_180: bool,
    cur_raw_x: i32,
    cur_raw_y: i32,
    touch_down: bool,
    pending_touch_state: Option<bool>,
    moved_since_sync: bool,
}

impl InputDecoder {
    pub fn new(transform: TouchTransform, screen_w: u32, screen_h: u32) -> Self {
        Self {
            transform,
            screen_w,
            screen_h,
            flipped_180: false,
            cur_raw_x: 0,
            cur_raw_y: 0,
            touch_down: false,
            pending_touch_state: None,
            moved_since_sync: false,
        }
    }

    pub fn set_flipped_180(&mut self, flipped: bool) {
        self.flipped_180 = flipped;
    }

    pub fn push(&mut self, ev: RawEvdevEvent) -> Option<InputEvent> {
        match ev.ev_type {
            EV_ABS => match ev.code {
                ABS_X | ABS_MT_POSITION_X => {
                    self.cur_raw_x = ev.value;
                    self.moved_since_sync = true;
                    None
                }
                ABS_Y | ABS_MT_POSITION_Y => {
                    self.cur_raw_y = ev.value;
                    self.moved_since_sync = true;
                    None
                }
                ABS_MT_TRACKING_ID => {
                    if ev.value < 0 {
                        self.pending_touch_state = Some(false);
                    } else if self.pending_touch_state != Some(false) {
                        self.pending_touch_state = Some(true);
                    }
                    None
                }
                ABS_MT_PRESSURE => {
                    if ev.value == 0 && self.touch_down {
                        self.pending_touch_state = Some(false);
                    } else if ev.value > 0 && !self.touch_down {
                        self.pending_touch_state = Some(true);
                    }
                    None
                }
                _ => None,
            },
            EV_KEY => match ev.code {
                BTN_TOUCH => {
                    self.pending_touch_state = Some(ev.value != 0);
                    None
                }
                KEY_F23 | KEY_PAGEDOWN if ev.value == 1 => {
                    Some(InputEvent::ButtonPress(if self.flipped_180 {
                        HardwareButton::PagePrev
                    } else {
                        HardwareButton::PageNext
                    }))
                }
                KEY_F24 | KEY_PAGEUP if ev.value == 1 => {
                    Some(InputEvent::ButtonPress(if self.flipped_180 {
                        HardwareButton::PageNext
                    } else {
                        HardwareButton::PagePrev
                    }))
                }
                KEY_POWER if ev.value == 1 => Some(InputEvent::ButtonPress(HardwareButton::Power)),
                KEY_SLEEP if ev.value == 1 => Some(InputEvent::CoverClosed),
                KEY_WAKEUP if ev.value == 1 => Some(InputEvent::CoverOpened),
                _ => None,
            },
            EV_SW if ev.code == SW_LID => {
                if ev.value != 0 {
                    Some(InputEvent::CoverClosed)
                } else {
                    Some(InputEvent::CoverOpened)
                }
            }
            EV_SYN if ev.code == SYN_REPORT || ev.code == SYN_MT_REPORT => {
                let (x, y) = self.transform.map_point(
                    self.cur_raw_x,
                    self.cur_raw_y,
                    self.screen_w,
                    self.screen_h,
                    self.flipped_180,
                );
                if let Some(next_down) = self.pending_touch_state.take() {
                    if next_down && !self.touch_down {
                        self.moved_since_sync = false;
                        self.touch_down = true;
                        return Some(InputEvent::TouchDown { x, y });
                    } else if !next_down && self.touch_down {
                        self.moved_since_sync = false;
                        self.touch_down = false;
                        return Some(InputEvent::TouchUp { x, y });
                    }
                }
                if self.touch_down && self.moved_since_sync {
                    self.moved_since_sync = false;
                    return Some(InputEvent::TouchMove { x, y });
                }
                None
            }
            _ => None,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

fn eviocgabs(axis: u16) -> libc::c_ulong {
    // _IOR('E', 0x40 + axis, struct input_absinfo) -> sizeof(InputAbsInfo) == 24 (0x18)
    0x8018_4540 | (axis as libc::c_ulong)
}

fn query_abs_max(file: &File, axis: u16) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    let mut info = InputAbsInfo::default();
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), eviocgabs(axis) as _, &mut info) };
    if ret == 0 && info.maximum > 0 {
        Some(info.maximum as u32)
    } else {
        None
    }
}

/// The highest raw `(x, y)` of a touchscreen; `None` for other input devices.
pub fn touch_range(file: &File) -> Option<(u32, u32)> {
    let axis = |mt, single| query_abs_max(file, mt).or_else(|| query_abs_max(file, single));
    Some((
        axis(ABS_MT_POSITION_X, ABS_X)?,
        axis(ABS_MT_POSITION_Y, ABS_Y)?,
    ))
}

/// Non-blocking reader multiplexing all `/dev/input/event*` devices on Kobo.
pub struct KoboInput {
    devices: Vec<File>,
    decoder: InputDecoder,
}

impl KoboInput {
    pub fn open_all(
        mut transform: TouchTransform,
        screen_w: u32,
        screen_h: u32,
    ) -> io::Result<Self> {
        let mut devices = Vec::new();
        for idx in 0..8 {
            let path = format!("/dev/input/event{idx}");
            if let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
            {
                if let Some((mx, my)) = touch_range(&file) {
                    eprintln!(
                        "ruelle-input: calibrated touch from {path} raw_max={mx}x{my} (swap_xy={}, mirror_x={}, mirror_y={})",
                        transform.swap_xy, transform.mirror_x, transform.mirror_y
                    );
                    transform.raw_max_x = mx;
                    transform.raw_max_y = my;
                }
                devices.push(file);
            }
        }
        Ok(Self {
            devices,
            decoder: InputDecoder::new(transform, screen_w, screen_h),
        })
    }

    pub fn set_flipped_180(&mut self, flipped: bool) {
        self.decoder.set_flipped_180(flipped);
    }

    /// Poll all attached `/dev/input/event*` descriptors and return decoded
    /// events with the kernel's time of each one in milliseconds. A slow screen
    /// update can delay this call, so only the kernel knows how long a finger
    /// was down.
    pub fn poll_events(&mut self) -> Vec<(i64, InputEvent)> {
        let mut out = Vec::new();
        let ev_size = std::mem::size_of::<libc::input_event>();
        let mut raw_buf = vec![0u8; ev_size];

        for dev in &mut self.devices {
            loop {
                match dev.read_exact(&mut raw_buf) {
                    Ok(()) => {
                        // SAFETY: `raw_buf` has exact size of `libc::input_event`.
                        let ev: libc::input_event = unsafe {
                            std::ptr::read_unaligned(raw_buf.as_ptr() as *const libc::input_event)
                        };
                        if let Some(decoded) = self.decoder.push(RawEvdevEvent {
                            ev_type: ev.type_,
                            code: ev.code,
                            value: ev.value,
                        }) {
                            // `time_t` is 32 bits wide on some targets.
                            #[allow(clippy::unnecessary_cast)]
                            let ms = ev.time.tv_sec as i64 * 1000 + ev.time.tv_usec as i64 / 1000;
                            out.push((ms, decoded));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmapped_points_map_back_to_the_same_pixel() {
        for bits in 0..8 {
            let t = TouchTransform {
                swap_xy: bits & 1 != 0,
                mirror_x: bits & 2 != 0,
                mirror_y: bits & 4 != 0,
                raw_max_x: 1447,
                raw_max_y: 1447,
            };
            for (x, y) in [(0, 0), (797, 62), (536, 724), (1071, 1447)] {
                let (rx, ry) = t.unmap_point(x, y, 1072, 1448);
                let (mx, my) = t.map_point(rx, ry, 1072, 1448, false);
                assert!((mx - x).abs() <= 1 && (my - y).abs() <= 1, "{t:?} {x},{y}");
            }
        }
    }

    #[test]
    fn decodes_multitouch_tap_buttons_flip_and_hall_cover() {
        let tf = TouchTransform {
            swap_xy: false,
            mirror_x: false,
            mirror_y: false,
            raw_max_x: 1072,
            raw_max_y: 1448,
        };
        let mut dec = InputDecoder::new(tf, 1072, 1448);

        assert!(dec
            .push(RawEvdevEvent {
                ev_type: EV_ABS,
                code: ABS_MT_TRACKING_ID,
                value: 1
            })
            .is_none());
        assert!(dec
            .push(RawEvdevEvent {
                ev_type: EV_ABS,
                code: ABS_MT_POSITION_X,
                value: 500
            })
            .is_none());
        assert!(dec
            .push(RawEvdevEvent {
                ev_type: EV_ABS,
                code: ABS_MT_POSITION_Y,
                value: 700
            })
            .is_none());
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SYN,
                code: SYN_REPORT,
                value: 0
            }),
            Some(InputEvent::TouchDown { x: 500, y: 700 })
        );
        assert!(dec
            .push(RawEvdevEvent {
                ev_type: EV_ABS,
                code: ABS_MT_TRACKING_ID,
                value: -1
            })
            .is_none());
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SYN,
                code: SYN_REPORT,
                value: 0
            }),
            Some(InputEvent::TouchUp { x: 500, y: 700 })
        );

        // Physical page buttons invert when flipped 180 degrees for left-handed reading
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_KEY,
                code: KEY_F23,
                value: 1
            }),
            Some(InputEvent::ButtonPress(HardwareButton::PageNext))
        );
        dec.set_flipped_180(true);
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_KEY,
                code: KEY_F23,
                value: 1
            }),
            Some(InputEvent::ButtonPress(HardwareButton::PagePrev))
        );

        // Magnetic sleep cover Hall sensor
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SW,
                code: SW_LID,
                value: 1
            }),
            Some(InputEvent::CoverClosed)
        );
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SW,
                code: SW_LID,
                value: 0
            }),
            Some(InputEvent::CoverOpened)
        );
    }

    #[test]
    fn decodes_snow_protocol_move_and_btn_touch_lift() {
        let tf = TouchTransform {
            swap_xy: false,
            mirror_x: false,
            mirror_y: false,
            raw_max_x: 1072,
            raw_max_y: 1448,
        };
        let mut dec = InputDecoder::new(tf, 1072, 1448);

        // Snow protocol touch down (tracking_id=0, BTN_TOUCH=1)
        dec.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_TRACKING_ID,
            value: 0,
        });
        dec.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_X,
            value: 200,
        });
        dec.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_Y,
            value: 400,
        });
        dec.push(RawEvdevEvent {
            ev_type: EV_KEY,
            code: BTN_TOUCH,
            value: 1,
        });
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SYN,
                code: SYN_REPORT,
                value: 0
            }),
            Some(InputEvent::TouchDown { x: 200, y: 400 })
        );

        // Snow protocol move frame resends ABS_MT_TRACKING_ID=0
        dec.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_TRACKING_ID,
            value: 0,
        });
        dec.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_X,
            value: 350,
        });
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SYN,
                code: SYN_REPORT,
                value: 0
            }),
            Some(InputEvent::TouchMove { x: 350, y: 400 })
        );

        // Snow protocol lift uses BTN_TOUCH=0 (no ABS_MT_TRACKING_ID=-1)
        dec.push(RawEvdevEvent {
            ev_type: EV_KEY,
            code: BTN_TOUCH,
            value: 0,
        });
        assert_eq!(
            dec.push(RawEvdevEvent {
                ev_type: EV_SYN,
                code: SYN_REPORT,
                value: 0
            }),
            Some(InputEvent::TouchUp { x: 350, y: 400 })
        );
    }
}
