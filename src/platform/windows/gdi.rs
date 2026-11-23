//! Text via GDI (fallback when DirectWrite is unavailable), using the system UI font. Draws straight into a 32bpp DIB.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::error::PlatformError;
use crate::framebuffer::Framebuffer;
use crate::text::{TextLayer, TextRasterizer, TextStyle};

pub struct SystemText {
    face: [u16; 32],
}

impl SystemText {
    pub fn new() -> Result<Self, PlatformError> {
        // The face of the system message font (normally Segoe UI).
        let mut ncm: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
        ncm.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
        let ok = unsafe {
            SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, &mut ncm as *mut _ as *mut _, 0)
        };
        if ok == 0 {
            return Err(PlatformError::Font("SystemParametersInfo failed".into()));
        }
        Ok(Self { face: ncm.lfMessageFont.lfFaceName })
    }
}

struct Gdi<T>(T, unsafe extern "system" fn(T) -> i32)
where
    T: Copy;

impl<T: Copy> Drop for Gdi<T> {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) };
    }
}

/// A GDI face name (31 UTF-16 units plus NUL) for a font family.
fn face_from(name: &str) -> [u16; 32] {
    let mut face = [0u16; 32];
    for (d, c) in face[..31].iter_mut().zip(name.encode_utf16()) {
        *d = c;
    }
    face
}

impl TextRasterizer for SystemText {
    fn draw(&mut self, text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError> {
        let face = style.font.as_deref().map(face_from).unwrap_or(self.face);
        // Prefer DirectWrite (full color emoji); GDI is monochrome-only.
        match super::dwrite::draw(&face, text, style) {
            Ok(layer) => return Ok(layer),
            Err(e) => eprintln!("nexus-cli: DirectWrite failed, falling back to GDI: {e}"),
        }
        let mut layer = TextLayer::transparent();
        let (w, h) = (Framebuffer::WIDTH as i32, Framebuffer::HEIGHT as i32);
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(PlatformError::Font("CreateCompatibleDC failed".into()));
            }
            let _dc = Gdi(dc, DeleteDC);

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut core::ffi::c_void = null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                return Err(PlatformError::Font("CreateDIBSection failed".into()));
            }
            let _bmp = Gdi(bmp, DeleteObject_);
            // The DIB starts zeroed (black). Text is drawn white on it, and the
            // resulting intensity is the glyph coverage.
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, Framebuffer::STRIDE * Framebuffer::HEIGHT);

            let font = CreateFontW(
                -(style.px_height as i32), 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32, DEFAULT_PITCH as u32, face.as_ptr(),
            );
            if font.is_null() {
                return Err(PlatformError::Font("CreateFontW failed".into()));
            }
            let _font = Gdi(font, DeleteObject_);

            let old_bmp = SelectObject(dc, bmp);
            let old_font = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);

            let wide: Vec<u16> = text.encode_utf16().collect();
            let r = style.rect;
            let mut rect = windows_sys::Win32::Foundation::RECT {
                left: r.x as i32,
                top: r.y as i32,
                right: (r.x + r.w) as i32,
                bottom: (r.y + r.h) as i32,
            };
            DrawTextW(
                dc, wide.as_ptr(), wide.len() as i32, &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            GdiFlush();
            SelectObject(dc, old_font);
            SelectObject(dc, old_bmp);

            // Coverage -> premultiplied foreground color with that alpha.
            let crate::framebuffer::Rgb(r, g, b) = style.fg;
            for (out, src) in layer.data_mut().chunks_exact_mut(4).zip(pixels.chunks_exact(4)) {
                let cov = src[1] as u32; // grayscale AA: any channel works
                let pm = |c: u8| ((c as u32 * cov + 127) / 255) as u8;
                out.copy_from_slice(&[pm(b), pm(g), pm(r), cov as u8]);
            }
        }
        let _ = null::<u8>();
        Ok(layer)
    }
}

#[allow(non_snake_case)]
unsafe extern "system" fn DeleteObject_(o: HBITMAP) -> i32 {
    unsafe { DeleteObject(o as _) }
}
