//! 从 Windows exe 里抠出图标，转成 Slint 能画的 RGBA 位图。
//!
//! 走 User32 的 `PrivateExtractIconsW` 直接要 64px 的 HICON（比 `ExtractIconExW`
//! 拿到的 32px 清楚，详情页大图标也不糊），再经 `GetIconInfo` + `GetDIBits`
//! 转成 RGBA。没有 alpha 通道的老图标用掩码位图补透明度。

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, PrivateExtractIconsW, HICON, ICONINFO,
};

/// 解出来的原始 RGBA 位图（可跨线程传给界面线程再建 Image）。
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// 读取 exe 的图标（64px）。读不到返回 None，界面回退到内置图标。
pub fn exe_icon(path: &Path) -> Option<RgbaIcon> {
    if !path.is_file() {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let mut hicon = HICON::default();

    unsafe {
        // 先按 64px 要，失败再退到系统默认大图标
        let mut buf = [0u16; 260];
        if wide.len() < 260 {
            buf[..wide.len()].copy_from_slice(&wide);
            let mut icons = [HICON::default()];
            let n = PrivateExtractIconsW(&buf, 0, 64, 64, Some(&mut icons[..]), None, 0);
            if n > 0 && !icons[0].is_invalid() {
                hicon = icons[0];
            }
        }
        if hicon.is_invalid() {
            let zero = [0u16; 1];
            let path_w = if wide.is_empty() {
                windows::core::PCWSTR(zero.as_ptr())
            } else {
                windows::core::PCWSTR(wide.as_ptr())
            };
            let mut large = HICON::default();
            let n = ExtractIconExW(path_w, 0, Some(&mut large), None, 1);
            if n > 0 && !large.is_invalid() {
                hicon = large;
            }
        }
        if hicon.is_invalid() {
            return None;
        }
        let result = hicon_to_image(hicon);
        let _ = DestroyIcon(hicon);
        result
    }
}

unsafe fn hicon_to_image(hicon: HICON) -> Option<RgbaIcon> {
    let mut info = ICONINFO::default();
    GetIconInfo(hicon, &mut info).ok()?;

    let result = if info.hbmColor.is_invalid() {
        None
    } else {
        decode_bitmap(info.hbmColor, info.hbmMask)
    };

    if !info.hbmColor.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
    }
    if !info.hbmMask.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
    }
    result
}

unsafe fn decode_bitmap(color: HBITMAP, mask: HBITMAP) -> Option<RgbaIcon> {
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(color.0),
        size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut c_void),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    if w > 512 || h > 512 {
        return None;
    }

    let screen = GetDC(None);
    let memdc = CreateCompatibleDC(Some(screen));

    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // 负高度 = 从上到下
        biPlanes: 1,
        biBitCount: 32,
        biCompression: 0, // BI_RGB
        ..std::mem::zeroed()
    };
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let lines = GetDIBits(
        memdc,
        color,
        0,
        h as u32,
        Some(bgra.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    if lines == 0 {
        let _ = DeleteDC(memdc);
        ReleaseDC(None, screen);
        return None;
    }

    let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
    let mask_bits = if has_alpha {
        Vec::new()
    } else {
        read_mask(memdc, mask, w, h)
    };

    let _ = DeleteDC(memdc);
    ReleaseDC(None, screen);

    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = (y * w as usize + x) * 4;
            out[i] = bgra[i + 2]; // R
            out[i + 1] = bgra[i + 1]; // G
            out[i + 2] = bgra[i]; // B
            out[i + 3] = if has_alpha {
                bgra[i + 3]
            } else if y < mask_bits.len() && x / 8 < mask_bits[y].len() {
                // 掩码 1 = 透明
                if (mask_bits[y][x / 8] >> (7 - (x % 8))) & 1 == 1 {
                    0
                } else {
                    255
                }
            } else {
                255
            };
        }
    }
    Some(RgbaIcon {
        width: w as u32,
        height: h as u32,
        bytes: out,
    })
}
/// 读 1bpp 掩码位图（每行按 4 字节对齐）。失败返回空。
unsafe fn read_mask(
    memdc: windows::Win32::Graphics::Gdi::HDC,
    mask: HBITMAP,
    w: i32,
    h: i32,
) -> Vec<Vec<u8>> {
    if mask.is_invalid() {
        return Vec::new();
    }
    let stride = ((w as usize + 31) / 32) * 4;
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 1,
        biCompression: 0,
        ..std::mem::zeroed()
    };
    let mut raw = vec![0u8; stride * h as usize];
    let lines = GetDIBits(
        memdc,
        mask,
        0,
        h as u32,
        Some(raw.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    if lines == 0 {
        return Vec::new();
    }
    raw.chunks_exact(stride).map(|c| c.to_vec()).collect()
}
