//! Linux `/dev/fb0` framebuffer + universal Kobo EPDC waveform ioctl driver
//! covering i.MX6 (`mxcfb`), Allwinner B300 (`sunxi`), and MediaTek (`hwtcon`,
//! including Kaleido 3 color waveforms).

use crate::kobo::detect::{EpdcFamily, KoboHardwareInfo};
use crate::{Display, DisplaySpec, Rect, RefreshMode};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::io::AsRawFd;
use std::ptr;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

// i.MX6 mxcfb v1 / v2 update ioctl numbers
const MXCFB_SEND_UPDATE_V1: libc::c_ulong = 0x4044_462E;
const MXCFB_SEND_UPDATE_V2: libc::c_ulong = 0x4048_462E;

// MediaTek HWTCON EPDC ioctls (Mark 9–11, grayscale & Kaleido 3)
// _IOW('F', 0x2E, struct hwtcon_update_data) -> sizeof == 36 (0x24)
const HWTCON_SEND_UPDATE: libc::c_ulong = 0x4024_462E;
const HWTCON_WAIT_FOR_UPDATE_SUBMISSION: libc::c_ulong = 0x4004_4637;
const HWTCON_WAIT_FOR_UPDATE_COMPLETE: libc::c_ulong = 0xC008_462F;

// Allwinner sunxi disp2/eink2 update ioctl (Mark 8)
const SUNXI_DISP_EINK_UPDATE: libc::c_ulong = 0x4020_6400;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FbBitfield {
    pub offset: u32,
    pub length: u32,
    pub msb_right: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FbVarScreeninfo {
    pub xres: u32,
    pub yres: u32,
    pub xres_virtual: u32,
    pub yres_virtual: u32,
    pub xoffset: u32,
    pub yoffset: u32,
    pub bits_per_pixel: u32,
    pub grayscale: u32,
    pub red: FbBitfield,
    pub green: FbBitfield,
    pub blue: FbBitfield,
    pub transp: FbBitfield,
    pub nonstd: u32,
    pub activate: u32,
    pub height: u32,
    pub width: u32,
    pub accel_flags: u32,
    pub pixclock: u32,
    pub left_margin: u32,
    pub right_margin: u32,
    pub upper_margin: u32,
    pub lower_margin: u32,
    pub hsync_len: u32,
    pub vsync_len: u32,
    pub sync: u32,
    pub vmode: u32,
    pub rotate: u32,
    pub colorspace: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FbFixScreeninfo {
    pub id: [u8; 16],
    pub smem_start: libc::c_ulong,
    pub smem_len: u32,
    pub fb_type: u32,
    pub type_aux: u32,
    pub visual: u32,
    pub xpanstep: u16,
    pub ypanstep: u16,
    pub ywrapstep: u16,
    pub line_length: u32,
    pub mmio_start: libc::c_ulong,
    pub mmio_len: u32,
    pub accel: u32,
    pub capabilities: u16,
    pub reserved: [u16; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EpdcRect {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MxcfbUpdateData {
    pub update_region: EpdcRect,
    pub waveform_mode: u32,
    pub update_mode: u32,
    pub update_marker: u32,
    pub temp: i32,
    pub flags: u32,
    pub dither_mode: i32,
    pub quant_bit: i32,
    pub alt_buffer_data: [u32; 7],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HwtconUpdateData {
    pub update_region: EpdcRect,
    pub waveform_mode: u32,
    pub update_mode: u32,
    pub update_marker: u32,
    pub flags: u32,
    pub dither_mode: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HwtconUpdateMarkerData {
    pub update_marker: u32,
    pub collision_test: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SunxiEinkUpdate {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub waveform_mode: u32,
    pub update_marker: u32,
    pub is_flashing: u32,
    pub reserved: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Gray8,
    Rgb565,
    Bgra32,
}

/// Map logical Ruelle `RefreshMode` to the exact hardware waveform ID for each
/// Kobo SoC family (including Kaleido 3 color waveforms on Clara/Libra Colour).
pub fn select_waveform(
    epdc: EpdcFamily,
    is_kaleido3: bool,
    dark: bool,
    mode: RefreshMode,
) -> (u32, u32) {
    // Returns (waveform_mode, update_mode: 0 = partial, 1 = full)
    match epdc {
        EpdcFamily::Imx6Mxcfb => match mode {
            RefreshMode::FastMono => (4, 0), // WAVEFORM_MODE_A2, partial
            RefreshMode::Partial => (2, 0),  // WAVEFORM_MODE_GC16, partial
            RefreshMode::Full => (2, 1),     // WAVEFORM_MODE_GC16, full flashing clear
        },
        EpdcFamily::SunxiB300 => match mode {
            RefreshMode::FastMono => (0x10, 0), // EINK_A2_MODE
            RefreshMode::Partial => (0x04, 0),  // EINK_GC16_MODE partial
            RefreshMode::Full => (0x04, 1),     // EINK_GC16_MODE full
        },
        EpdcFamily::MediatekHwtcon => match (is_kaleido3, mode) {
            (_, RefreshMode::FastMono) => (1, 0), // HWTCON_WAVEFORM_MODE_DU (fast mono)
            (true, RefreshMode::Partial) => (10, 0), // HWTCON_WAVEFORM_MODE_GCC16 partial color
            (true, RefreshMode::Full) => (10, 1), // HWTCON_WAVEFORM_MODE_GCC16 full color
            // GLKW16 only redraws black areas when it is sent as a full update.
            (false, RefreshMode::Partial) if dark => (9, 1), // HWTCON_WAVEFORM_MODE_GLKW16
            (false, RefreshMode::Full) if dark => (8, 1),    // HWTCON_WAVEFORM_MODE_GCK16
            (false, RefreshMode::Partial) => (2, 0),         // HWTCON_WAVEFORM_MODE_GC16 partial
            (false, RefreshMode::Full) => (2, 1), // HWTCON_WAVEFORM_MODE_GC16 full flashing clear
        },
    }
}

/// Pack RGBA8888 staging pixels into native framebuffer bytes (Gray8, RGB565, or
/// BGRA32) with optional 180° left-handed rotation.
pub fn pack_rgba_to_fb(
    src_rgba: &[u8],
    dst_fb: &mut [u8],
    width: u32,
    height: u32,
    line_length: usize,
    fmt: PixelFormat,
    flipped_180: bool,
) {
    pack_rgba_to_fb_rect(
        src_rgba,
        dst_fb,
        width,
        height,
        line_length,
        fmt,
        flipped_180,
        Rect::full(width, height),
    );
}

/// Pack only the pixels inside `rect`; pixels outside keep their existing
/// framebuffer values (they are unchanged since the previous flush).
#[allow(clippy::too_many_arguments)]
pub fn pack_rgba_to_fb_rect(
    src_rgba: &[u8],
    dst_fb: &mut [u8],
    width: u32,
    height: u32,
    line_length: usize,
    fmt: PixelFormat,
    flipped_180: bool,
    rect: Rect,
) {
    let w = width as usize;
    let h = height as usize;
    let x0 = (rect.x as usize).min(w);
    let y0 = (rect.y as usize).min(h);
    let x1 = (rect.x as usize + rect.width as usize).min(w);
    let y1 = (rect.y as usize + rect.height as usize).min(h);

    for y in y0..y1 {
        let dst_y = if flipped_180 { h - 1 - y } else { y };
        let row_off = dst_y * line_length;
        for x in x0..x1 {
            let dst_x = if flipped_180 { w - 1 - x } else { x };
            let sidx = (y * w + x) * 4;
            let r = src_rgba[sidx];
            let g = src_rgba[sidx + 1];
            let b = src_rgba[sidx + 2];

            match fmt {
                PixelFormat::Gray8 => {
                    let off = row_off + dst_x;
                    if off < dst_fb.len() {
                        let luma = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        dst_fb[off] = luma;
                    }
                }
                PixelFormat::Rgb565 => {
                    let off = row_off + dst_x * 2;
                    if off + 1 < dst_fb.len() {
                        let px: u16 =
                            ((r as u16 & 0xF8) << 8) | ((g as u16 & 0xFC) << 3) | ((b as u16) >> 3);
                        let bytes = px.to_le_bytes();
                        dst_fb[off] = bytes[0];
                        dst_fb[off + 1] = bytes[1];
                    }
                }
                PixelFormat::Bgra32 => {
                    let off = row_off + dst_x * 4;
                    if off + 3 < dst_fb.len() {
                        dst_fb[off] = b;
                        dst_fb[off + 1] = g;
                        dst_fb[off + 2] = r;
                        dst_fb[off + 3] = 255;
                    }
                }
            }
        }
    }
}

pub struct KoboDisplay {
    fb_file: File,
    mmap_ptr: *mut u8,
    mmap_len: usize,
    fb_offset: usize,
    line_length: usize,
    pixel_format: PixelFormat,
    spec: DisplaySpec,
    epdc: EpdcFamily,
    is_kaleido3: bool,
    dark: bool,
    flipped_180: bool,
    marker: u32,
    staging: Vec<u8>,
}

/// Align an update rectangle outward to 16-pixel boundaries clamped to the
/// screen dimensions (required by MediaTek HWTCON to avoid 1px edge clipping).
pub fn align_rect_16(rect: Rect, max_w: u32, max_h: u32) -> Rect {
    let x1 = (rect.x & !15).min(max_w);
    let y1 = (rect.y & !15).min(max_h);
    let right = rect.x.saturating_add(rect.width).min(max_w);
    let bottom = rect.y.saturating_add(rect.height).min(max_h);
    let x2 = right.div_ceil(16).saturating_mul(16).min(max_w);
    let y2 = bottom.div_ceil(16).saturating_mul(16).min(max_h);
    Rect {
        x: x1,
        y: y1,
        width: x2.saturating_sub(x1),
        height: y2.saturating_sub(y1),
    }
}

impl KoboDisplay {
    pub fn open(info: &KoboHardwareInfo, fb_path: &str) -> io::Result<Self> {
        let fb_file = OpenOptions::new().read(true).write(true).open(fb_path)?;
        let fd = fb_file.as_raw_fd();

        let mut vinfo = FbVarScreeninfo::default();
        let mut finfo = FbFixScreeninfo::default();

        // SAFETY: standard Linux fbdev ioctls with matching C structs.
        unsafe {
            if libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut vinfo) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut finfo) < 0 {
                return Err(io::Error::last_os_error());
            }
        }

        // If kernel/boot animator left /dev/fb0 in landscape, switch to Kobo's
        // canonical upright portrait rotation (3 = 270° CCW) and re-query info.
        if vinfo.xres > vinfo.yres {
            let mut next_vinfo = vinfo;
            next_vinfo.rotate = 3;
            unsafe {
                if libc::ioctl(fd, 0x4601 as _, &mut next_vinfo) == 0 {
                    let _ = libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut vinfo);
                    let _ = libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut finfo);
                }
            }
        }

        let fb_id = String::from_utf8_lossy(
            &finfo.id[..finfo
                .id
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(finfo.id.len())],
        )
        .to_string();

        let width = if vinfo.xres > 0 {
            vinfo.xres
        } else {
            info.display.width
        };
        let height = if vinfo.yres > 0 {
            vinfo.yres
        } else {
            info.display.height
        };
        let pixel_format = match vinfo.bits_per_pixel {
            8 => PixelFormat::Gray8,
            16 => PixelFormat::Rgb565,
            _ => PixelFormat::Bgra32,
        };
        let line_length = if finfo.line_length > 0 {
            finfo.line_length as usize
        } else {
            width as usize * (vinfo.bits_per_pixel.max(8) as usize / 8)
        };
        let fb_offset = (vinfo.yoffset as usize).saturating_mul(line_length);
        let required_len = fb_offset.saturating_add(line_length * height as usize);
        let mmap_len = (finfo.smem_len as usize).max(required_len);

        eprintln!(
            "ruelle-epdc: opened {fb_path} id={fb_id:?} res={width}x{height} virt={}x{} yoff={} bpp={} gray={} rot={} stride={} smem={}",
            vinfo.xres_virtual,
            vinfo.yres_virtual,
            vinfo.yoffset,
            vinfo.bits_per_pixel,
            vinfo.grayscale,
            vinfo.rotate,
            line_length,
            finfo.smem_len
        );

        // SAFETY: mapping valid fd for read/write framebuffer access.
        let mmap_ptr = unsafe {
            let ptr = libc::mmap(
                ptr::null_mut(),
                mmap_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            );
            if ptr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            ptr as *mut u8
        };

        let mut spec = info.display;
        spec.width = width;
        spec.height = height;

        // Runtime fb id overrides heuristic if kernel explicitly reports "hwtcon"
        let epdc = if fb_id.eq_ignore_ascii_case("hwtcon") {
            EpdcFamily::MediatekHwtcon
        } else {
            info.epdc
        };

        Ok(Self {
            fb_file,
            mmap_ptr,
            mmap_len,
            fb_offset: if fb_offset < mmap_len { fb_offset } else { 0 },
            line_length,
            pixel_format,
            spec,
            epdc,
            is_kaleido3: info.is_kaleido3,
            flipped_180: false,
            dark: false,
            marker: 1,
            staging: vec![255u8; (width * height * 4) as usize],
        })
    }

    pub fn set_flipped_180(&mut self, flipped: bool) {
        self.flipped_180 = flipped;
    }

    fn dispatch_epdc_update(&mut self, rect: Rect, mode: RefreshMode) {
        if rect.width <= 1 || rect.height <= 1 {
            return;
        }

        let (waveform_mode, update_mode) =
            select_waveform(self.epdc, self.is_kaleido3, self.dark, mode);
        self.marker = self.marker.wrapping_add(1).max(1);
        let fd = self.fb_file.as_raw_fd();

        match self.epdc {
            EpdcFamily::Imx6Mxcfb => {
                let data = MxcfbUpdateData {
                    update_region: EpdcRect {
                        top: rect.y,
                        left: rect.x,
                        width: rect.width,
                        height: rect.height,
                    },
                    waveform_mode,
                    update_mode,
                    update_marker: self.marker,
                    temp: 0x1001, // TEMP_USE_AMBIENT
                    flags: 0,
                    dither_mode: 0,
                    quant_bit: 0,
                    alt_buffer_data: [0; 7],
                };
                // Try v2 first, fall back to v1 on Mark 6 kernels.
                unsafe {
                    if libc::ioctl(fd, MXCFB_SEND_UPDATE_V2 as _, &data) < 0
                        && libc::ioctl(fd, MXCFB_SEND_UPDATE_V1 as _, &data) < 0
                    {
                        eprintln!(
                            "ruelle-epdc: mxcfb send_update failed: {}",
                            io::Error::last_os_error()
                        );
                    }
                }
            }
            EpdcFamily::SunxiB300 => {
                let data = SunxiEinkUpdate {
                    left: rect.x,
                    top: rect.y,
                    right: (rect.x + rect.width).saturating_sub(1),
                    bottom: (rect.y + rect.height).saturating_sub(1),
                    waveform_mode,
                    update_marker: self.marker,
                    is_flashing: update_mode,
                    reserved: 0,
                };
                unsafe {
                    if libc::ioctl(fd, SUNXI_DISP_EINK_UPDATE as _, &data) < 0 {
                        eprintln!(
                            "ruelle-epdc: sunxi send_update failed: {}",
                            io::Error::last_os_error()
                        );
                    }
                }
            }
            EpdcFamily::MediatekHwtcon => {
                // Wake MediaTek EPDC power domain if proc hook is present
                let _ = std::fs::write("/proc/hwtcon/cmd", "fiti_power 1");

                let aligned = align_rect_16(rect, self.spec.width, self.spec.height);
                if aligned.width <= 1 || aligned.height <= 1 {
                    return;
                }
                let data = HwtconUpdateData {
                    update_region: EpdcRect {
                        top: aligned.y,
                        left: aligned.x,
                        width: aligned.width,
                        height: aligned.height,
                    },
                    waveform_mode,
                    update_mode,
                    update_marker: self.marker,
                    flags: 0,
                    dither_mode: 0,
                };
                unsafe {
                    if libc::ioctl(fd, HWTCON_SEND_UPDATE as _, &data) < 0 {
                        eprintln!(
                            "ruelle-epdc: HWTCON_SEND_UPDATE failed: {}",
                            io::Error::last_os_error()
                        );
                    } else if mode == RefreshMode::Full {
                        let mut wait = HwtconUpdateMarkerData {
                            update_marker: self.marker,
                            collision_test: 0,
                        };
                        let _ = libc::ioctl(fd, HWTCON_WAIT_FOR_UPDATE_COMPLETE as _, &mut wait);
                    } else {
                        let mut sub_marker = self.marker;
                        let _ = libc::ioctl(
                            fd,
                            HWTCON_WAIT_FOR_UPDATE_SUBMISSION as _,
                            &mut sub_marker,
                        );
                    }
                }
            }
        }
    }
}

impl Drop for KoboDisplay {
    fn drop(&mut self) {
        if !self.mmap_ptr.is_null() && self.mmap_len > 0 {
            unsafe {
                libc::munmap(self.mmap_ptr as *mut libc::c_void, self.mmap_len);
            }
        }
    }
}

impl Display for KoboDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.staging
    }

    fn flush(&mut self, rect: Rect, mode: RefreshMode) {
        // SAFETY: `mmap_ptr` is valid for `mmap_len` bytes until Drop and `fb_offset < mmap_len`.
        let fb_slice = unsafe {
            std::slice::from_raw_parts_mut(
                self.mmap_ptr.add(self.fb_offset),
                self.mmap_len - self.fb_offset,
            )
        };
        pack_rgba_to_fb_rect(
            &self.staging,
            fb_slice,
            self.spec.width,
            self.spec.height,
            self.line_length,
            self.pixel_format,
            self.flipped_180,
            rect,
        );
        self.dispatch_epdc_update(rect, mode);
    }

    fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hwtcon_struct_matches_kernel_ioctl_abi_size() {
        // HWTCON_SEND_UPDATE = _IOW('F', 0x2E, struct hwtcon_update_data) -> size 0x24 (36 bytes)
        assert_eq!(std::mem::size_of::<HwtconUpdateData>(), 36);
        assert_eq!(std::mem::size_of::<HwtconUpdateMarkerData>(), 8);
    }

    #[test]
    fn waveform_selection_handles_all_three_soc_families_and_kaleido3() {
        assert_eq!(
            select_waveform(EpdcFamily::Imx6Mxcfb, false, false, RefreshMode::FastMono),
            (4, 0)
        );
        assert_eq!(
            select_waveform(EpdcFamily::SunxiB300, false, false, RefreshMode::Full),
            (0x04, 1)
        );
        assert_eq!(
            select_waveform(
                EpdcFamily::MediatekHwtcon,
                true,
                false,
                RefreshMode::Partial
            ),
            (10, 0)
        );
        assert_eq!(
            select_waveform(
                EpdcFamily::MediatekHwtcon,
                false,
                false,
                RefreshMode::Partial
            ),
            (2, 0)
        );
        assert_eq!(
            select_waveform(
                EpdcFamily::MediatekHwtcon,
                false,
                false,
                RefreshMode::FastMono
            ),
            (1, 0)
        );
    }

    #[test]
    fn dark_pages_use_the_black_page_waveforms_on_mono_mediatek_only() {
        let mtk = EpdcFamily::MediatekHwtcon;
        assert_eq!(
            select_waveform(mtk, false, true, RefreshMode::Partial),
            (9, 1)
        );
        assert_eq!(select_waveform(mtk, false, true, RefreshMode::Full), (8, 1));
        for (epdc, kaleido3) in [
            (mtk, true),
            (EpdcFamily::Imx6Mxcfb, false),
            (EpdcFamily::SunxiB300, false),
        ] {
            for mode in [RefreshMode::Partial, RefreshMode::Full] {
                assert_eq!(
                    select_waveform(epdc, kaleido3, true, mode),
                    select_waveform(epdc, kaleido3, false, mode)
                );
            }
        }
    }

    #[test]
    fn align_rect_16_expands_and_clamps_to_screen_bounds() {
        let aligned = align_rect_16(
            Rect {
                x: 5,
                y: 19,
                width: 100,
                height: 50,
            },
            1072,
            1448,
        );
        assert_eq!(
            aligned,
            Rect {
                x: 0,
                y: 16,
                width: 112,
                height: 64,
            }
        );
    }

    #[test]
    fn pixel_packing_supports_rgb565_gray8_bgra32_and_180_flip() {
        // 2x1 image: pure red, pure white
        let src = [255u8, 0, 0, 255, 255, 255, 255, 255];

        let mut rgb565 = [0u8; 4];
        pack_rgba_to_fb(&src, &mut rgb565, 2, 1, 4, PixelFormat::Rgb565, false);
        assert_eq!(u16::from_le_bytes([rgb565[0], rgb565[1]]), 0xF800);
        assert_eq!(u16::from_le_bytes([rgb565[2], rgb565[3]]), 0xFFFF);

        let mut bgra_flipped = [0u8; 8];
        pack_rgba_to_fb(&src, &mut bgra_flipped, 2, 1, 8, PixelFormat::Bgra32, true);
        // Pixel 0 becomes white, pixel 1 becomes BGRA red (0, 0, 255, 255)
        assert_eq!(&bgra_flipped[0..4], &[255, 255, 255, 255]);
        assert_eq!(&bgra_flipped[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn rect_packing_updates_only_the_requested_region() {
        let src = [255u8, 0, 0, 255, 255, 255, 255, 255];
        let mut partial = [7u8; 4];
        pack_rgba_to_fb_rect(
            &src,
            &mut partial,
            2,
            1,
            2,
            PixelFormat::Gray8,
            false,
            Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 1,
            },
        );
        assert_eq!(partial, [7u8; 4]);
        pack_rgba_to_fb_rect(
            &src,
            &mut partial,
            2,
            1,
            2,
            PixelFormat::Gray8,
            false,
            Rect {
                x: 1,
                y: 0,
                width: 1,
                height: 1,
            },
        );
        assert_eq!(partial[0], 7);
        assert_eq!(partial[1], 255);
        let mut full = [0u8; 2];
        pack_rgba_to_fb(&src, &mut full, 2, 1, 2, PixelFormat::Gray8, false);
        assert_eq!(&partial[1..2], &full[1..2]);
    }
}
