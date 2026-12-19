//! `ruelle-hil-tool`: self-contained ARMv7 hardware-in-the-loop utility for
//! real Kobo devices — captures `/dev/fb0` straight to PNG and injects touch,
//! swipe, long-press, and hardware key events via `/dev/uinput`.

mod dhcp;

use ruelle_platform::kobo::detect::detect;
use ruelle_platform::kobo::epdc::{FbFixScreeninfo, FbVarScreeninfo, PixelFormat};
use ruelle_platform::kobo::input::{
    RawEvdevEvent, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID, BTN_TOUCH, EV_ABS,
    EV_KEY, EV_SYN, KEY_F23, KEY_F24, KEY_POWER, KEY_SLEEP, KEY_WAKEUP, SYN_REPORT,
};
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::Duration;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

// Linux uinput ioctl constants (architecture-independent on Linux ARMv7/x86_64)
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;

#[repr(C)]
struct UinputUserDev {
    name: [u8; 80],
    id_bustype: u16,
    id_vendor: u16,
    id_product: u16,
    id_version: u16,
    ff_effects_max: u32,
    absmax: [i32; 64],
    absmin: [i32; 64],
    absfuzz: [i32; 64],
    absflat: [i32; 64],
}

impl Default for UinputUserDev {
    fn default() -> Self {
        Self {
            name: [0; 80],
            id_bustype: 0x06, // BUS_VIRTUAL
            id_vendor: 0x1234,
            id_product: 0x5678,
            id_version: 1,
            ff_effects_max: 0,
            absmax: [0; 64],
            absmin: [0; 64],
            absfuzz: [0; 64],
            absflat: [0; 64],
        }
    }
}

/// Decode raw Linux framebuffer bytes (Gray8, RGB565, or BGRA32) into RGBA8888.
pub fn decode_fb_to_rgba(
    raw: &[u8],
    width: u32,
    height: u32,
    line_length: usize,
    fmt: PixelFormat,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![255u8; w * h * 4];

    for y in 0..h {
        let row_off = y * line_length;
        for x in 0..w {
            let dst = (y * w + x) * 4;
            match fmt {
                PixelFormat::Gray8 => {
                    let g = raw.get(row_off + x).copied().unwrap_or(255);
                    out[dst] = g;
                    out[dst + 1] = g;
                    out[dst + 2] = g;
                }
                PixelFormat::Rgb565 => {
                    let off = row_off + x * 2;
                    if off + 1 < raw.len() {
                        let px = u16::from_le_bytes([raw[off], raw[off + 1]]);
                        out[dst] = (((px >> 11) & 0x1F) * 255 / 31) as u8;
                        out[dst + 1] = (((px >> 5) & 0x3F) * 255 / 63) as u8;
                        out[dst + 2] = ((px & 0x1F) * 255 / 31) as u8;
                    }
                }
                PixelFormat::Bgra32 => {
                    let off = row_off + x * 4;
                    if off + 3 < raw.len() {
                        out[dst] = raw[off + 2];
                        out[dst + 1] = raw[off + 1];
                        out[dst + 2] = raw[off];
                    }
                }
            }
            out[dst + 3] = 255;
        }
    }
    out
}

pub fn build_tap_events(x: i32, y: i32) -> Vec<RawEvdevEvent> {
    vec![
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_TRACKING_ID,
            value: 1,
        },
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_X,
            value: x,
        },
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_Y,
            value: y,
        },
        RawEvdevEvent {
            ev_type: EV_KEY,
            code: BTN_TOUCH,
            value: 1,
        },
        RawEvdevEvent {
            ev_type: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        },
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_TRACKING_ID,
            value: -1,
        },
        RawEvdevEvent {
            ev_type: EV_KEY,
            code: BTN_TOUCH,
            value: 0,
        },
        RawEvdevEvent {
            ev_type: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        },
    ]
}

pub fn build_swipe_events(x1: i32, y1: i32, x2: i32, y2: i32, steps: usize) -> Vec<RawEvdevEvent> {
    let steps = steps.max(2);
    let mut evs = vec![
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_TRACKING_ID,
            value: 1,
        },
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_X,
            value: x1,
        },
        RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_Y,
            value: y1,
        },
        RawEvdevEvent {
            ev_type: EV_KEY,
            code: BTN_TOUCH,
            value: 1,
        },
        RawEvdevEvent {
            ev_type: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        },
    ];
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let cx = (x1 as f32 + (x2 - x1) as f32 * t).round() as i32;
        let cy = (y1 as f32 + (y2 - y1) as f32 * t).round() as i32;
        evs.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_X,
            value: cx,
        });
        evs.push(RawEvdevEvent {
            ev_type: EV_ABS,
            code: ABS_MT_POSITION_Y,
            value: cy,
        });
        evs.push(RawEvdevEvent {
            ev_type: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        });
    }
    evs.push(RawEvdevEvent {
        ev_type: EV_ABS,
        code: ABS_MT_TRACKING_ID,
        value: -1,
    });
    evs.push(RawEvdevEvent {
        ev_type: EV_KEY,
        code: BTN_TOUCH,
        value: 0,
    });
    evs.push(RawEvdevEvent {
        ev_type: EV_SYN,
        code: SYN_REPORT,
        value: 0,
    });
    evs
}

pub fn key_name_to_code(name: &str) -> Option<u16> {
    match name.trim().to_ascii_lowercase().as_str() {
        "page-next" | "next" => Some(KEY_F23),
        "page-prev" | "prev" => Some(KEY_F24),
        "power" => Some(KEY_POWER),
        "cover-close" | "sleep" => Some(KEY_SLEEP),
        "cover-open" | "wake" => Some(KEY_WAKEUP),
        _ => None,
    }
}

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())
}

fn capture_framebuffer(fb_path: &str, out_path: &Path) -> Result<(), String> {
    let mut file = File::open(fb_path).map_err(|e| format!("open {fb_path}: {e}"))?;
    let fd = file.as_raw_fd();
    let mut vinfo = FbVarScreeninfo::default();
    let mut finfo = FbFixScreeninfo::default();
    unsafe {
        if libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut vinfo) < 0 {
            return Err(format!(
                "FBIOGET_VSCREENINFO failed: {}",
                io::Error::last_os_error()
            ));
        }
        if libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut finfo) < 0 {
            return Err(format!(
                "FBIOGET_FSCREENINFO failed: {}",
                io::Error::last_os_error()
            ));
        }
    }
    let fmt = match vinfo.bits_per_pixel {
        8 => PixelFormat::Gray8,
        16 => PixelFormat::Rgb565,
        _ => PixelFormat::Bgra32,
    };
    let line_len = (finfo.line_length as usize)
        .max(vinfo.xres as usize * (vinfo.bits_per_pixel.max(8) as usize / 8));
    let byte_len = line_len * vinfo.yres as usize;
    let y_byte_off = (vinfo.yoffset as u64).saturating_mul(line_len as u64);
    if y_byte_off > 0 {
        use std::io::Seek;
        let _ = file.seek(io::SeekFrom::Start(y_byte_off));
    }
    let mut raw = vec![0u8; byte_len];
    file.read_exact(&mut raw)
        .map_err(|e| format!("read framebuffer {fb_path}: {e}"))?;
    let rgba = decode_fb_to_rgba(&raw, vinfo.xres, vinfo.yres, line_len, fmt);
    write_png(out_path, vinfo.xres, vinfo.yres, &rgba)
}

fn emit_uinput_events(events: &[RawEvdevEvent], step_delay_ms: u64) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| format!("open /dev/uinput: {e}"))?;
    let fd = file.as_raw_fd();

    unsafe {
        libc::ioctl(fd, UI_SET_EVBIT as _, EV_SYN as libc::c_int);
        libc::ioctl(fd, UI_SET_EVBIT as _, EV_KEY as libc::c_int);
        libc::ioctl(fd, UI_SET_EVBIT as _, EV_ABS as libc::c_int);
        for key in [
            BTN_TOUCH, KEY_F23, KEY_F24, KEY_POWER, KEY_SLEEP, KEY_WAKEUP,
        ] {
            libc::ioctl(fd, UI_SET_KEYBIT as _, key as libc::c_int);
        }
        for abs in [ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID] {
            libc::ioctl(fd, UI_SET_ABSBIT as _, abs as libc::c_int);
        }
    }

    let mut udev = UinputUserDev::default();
    let label = b"ruelle-hil-uinput";
    udev.name[..label.len()].copy_from_slice(label);
    udev.absmax[ABS_MT_POSITION_X as usize] = 2048;
    udev.absmax[ABS_MT_POSITION_Y as usize] = 2048;
    udev.absmax[ABS_MT_TRACKING_ID as usize] = 65535;

    let udev_bytes = unsafe {
        std::slice::from_raw_parts(
            (&udev as *const UinputUserDev) as *const u8,
            std::mem::size_of::<UinputUserDev>(),
        )
    };
    file.write_all(udev_bytes).map_err(|e| e.to_string())?;
    unsafe {
        if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
            return Err(format!(
                "UI_DEV_CREATE failed: {}",
                io::Error::last_os_error()
            ));
        }
    }
    thread::sleep(Duration::from_millis(80));

    for ev in events {
        let mut raw_ev: libc::input_event = unsafe { std::mem::zeroed() };
        raw_ev.type_ = ev.ev_type;
        raw_ev.code = ev.code;
        raw_ev.value = ev.value;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&raw_ev as *const libc::input_event) as *const u8,
                std::mem::size_of::<libc::input_event>(),
            )
        };
        file.write_all(bytes).map_err(|e| e.to_string())?;
        if ev.ev_type == EV_SYN && step_delay_ms > 0 {
            thread::sleep(Duration::from_millis(step_delay_ms));
        }
    }

    unsafe {
        let _ = libc::ioctl(fd, UI_DEV_DESTROY as _);
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("--help");

    match cmd {
        "--version" | "-V" => {
            println!("ruelle-hil-tool {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "info" => {
            match detect() {
                Some(info) => println!(
                    "model={} id={} codename={} epdc={:?} res={}x{} color={}",
                    info.model_name,
                    info.model_id,
                    info.codename,
                    info.epdc,
                    info.display.width,
                    info.display.height,
                    info.is_kaleido3
                ),
                None => println!("no Kobo hardware detected"),
            }
            Ok(())
        }
        "screenshot" => {
            let out = args
                .get(2)
                .ok_or("usage: ruelle-hil-tool screenshot <out.png>")?;
            let fb = args.get(3).map(String::as_str).unwrap_or("/dev/fb0");
            capture_framebuffer(fb, Path::new(out))
        }
        "tap" => {
            let x: i32 = args
                .get(2)
                .ok_or("usage: tap <x> <y>")?
                .parse()
                .map_err(|_| "invalid x")?;
            let y: i32 = args
                .get(3)
                .ok_or("usage: tap <x> <y>")?
                .parse()
                .map_err(|_| "invalid y")?;
            emit_uinput_events(&build_tap_events(x, y), 30)
        }
        "long-press" => {
            let x: i32 = args
                .get(2)
                .ok_or("usage: long-press <x> <y> [ms]")?
                .parse()
                .map_err(|_| "invalid x")?;
            let y: i32 = args
                .get(3)
                .ok_or("usage: long-press <x> <y> [ms]")?
                .parse()
                .map_err(|_| "invalid y")?;
            let ms: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(700);
            emit_uinput_events(&build_tap_events(x, y), ms)
        }
        "swipe" => {
            let x1: i32 = args
                .get(2)
                .ok_or("usage: swipe <x1> <y1> <x2> <y2>")?
                .parse()
                .map_err(|_| "x1")?;
            let y1: i32 = args
                .get(3)
                .ok_or("usage: swipe <x1> <y1> <x2> <y2>")?
                .parse()
                .map_err(|_| "y1")?;
            let x2: i32 = args
                .get(4)
                .ok_or("usage: swipe <x1> <y1> <x2> <y2>")?
                .parse()
                .map_err(|_| "x2")?;
            let y2: i32 = args
                .get(5)
                .ok_or("usage: swipe <x1> <y1> <x2> <y2>")?
                .parse()
                .map_err(|_| "y2")?;
            emit_uinput_events(&build_swipe_events(x1, y1, x2, y2, 8), 25)
        }
        "key" => {
            let name = args
                .get(2)
                .ok_or("usage: key <page-next|page-prev|power|cover-close|cover-open>")?;
            let code = key_name_to_code(name).ok_or_else(|| format!("unknown key: {name}"))?;
            let evs = vec![
                RawEvdevEvent {
                    ev_type: EV_KEY,
                    code,
                    value: 1,
                },
                RawEvdevEvent {
                    ev_type: EV_SYN,
                    code: SYN_REPORT,
                    value: 0,
                },
                RawEvdevEvent {
                    ev_type: EV_KEY,
                    code,
                    value: 0,
                },
                RawEvdevEvent {
                    ev_type: EV_SYN,
                    code: SYN_REPORT,
                    value: 0,
                },
            ];
            emit_uinput_events(&evs, 40)
        }
        "dhcp-serve" => {
            let usage = "usage: dhcp-serve <interface> <own-ip> <client-ip>";
            let iface = args.get(2).ok_or(usage)?;
            let server = args.get(3).and_then(|s| s.parse().ok()).ok_or(usage)?;
            let client = args.get(4).and_then(|s| s.parse().ok()).ok_or(usage)?;
            dhcp::serve(iface, server, client)
        }
        _ => {
            println!("ruelle-hil-tool — subcommands: info | screenshot <out.png> | tap <x> <y> | long-press <x> <y> [ms] | swipe <x1> <y1> <x2> <y2> | key <name> | dhcp-serve <interface> <own-ip> <client-ip>");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rgb565_gray8_and_bgra32_framebuffers_cleanly() {
        // Pure green RGB565 (0x07E0)
        let rgb565 = 0x07E0u16.to_le_bytes();
        let rgba = decode_fb_to_rgba(&rgb565, 1, 1, 2, PixelFormat::Rgb565);
        assert_eq!(rgba, vec![0, 255, 0, 255]);

        let gray = [128u8];
        let rgba_g = decode_fb_to_rgba(&gray, 1, 1, 1, PixelFormat::Gray8);
        assert_eq!(rgba_g, vec![128, 128, 128, 255]);

        let bgra = [10u8, 20, 30, 255];
        let rgba_b = decode_fb_to_rgba(&bgra, 1, 1, 4, PixelFormat::Bgra32);
        assert_eq!(rgba_b, vec![30, 20, 10, 255]);
    }

    #[test]
    fn generates_valid_uinput_tap_and_swipe_sequences() {
        let tap = build_tap_events(500, 700);
        assert_eq!(tap.len(), 8);
        assert_eq!(tap[0].code, ABS_MT_TRACKING_ID);
        assert_eq!(tap[0].value, 1);
        assert_eq!(tap[5].value, -1);

        let swipe = build_swipe_events(900, 700, 200, 700, 5);
        assert!(swipe.len() > 15);
        assert_eq!(key_name_to_code("page-next"), Some(KEY_F23));
        assert_eq!(key_name_to_code("page-prev"), Some(KEY_F24));
    }
}
