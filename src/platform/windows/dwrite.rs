//! Color text via DirectWrite + Direct2D 1.1 (needs Windows 8.1+).
//!
//! `ID2D1DeviceContext` is required for color-font glyphs (Segoe UI Emoji);
//! the older DC/WIC render targets only draw monochrome. We draw on a
//! Direct3D 11 device (hardware, else WARP software) into a GPU bitmap, then
//! copy it back to the CPU. Glyphs from color fonts are drawn in full color,
//! everything else in `style.fg`.

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_MAP_OPTIONS_READ, D2D1CreateFactory, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, PCWSTR, Result as WinResult};

use crate::error::PlatformError;
use crate::framebuffer::{Framebuffer, Rgb};
use crate::text::{TextLayer, TextStyle};

fn err(op: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Font(format!("{op}: {e}"))
}

fn create_d3d_device() -> WinResult<ID3D11Device> {
    let mut last = None;
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let r = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        match (r, device) {
            (Ok(()), Some(d)) => return Ok(d),
            (Err(e), _) => last = Some(e),
            _ => {}
        }
    }
    Err(last.unwrap_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1))))
}

/// `face` is a NUL-terminated UTF-16 font family name.
/// Renders onto a transparent layer (premultiplied alpha, as Direct2D produces).
pub fn draw(face: &[u16], text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError> {
    let mut layer = TextLayer::transparent();
    let (w, h) = (Framebuffer::WIDTH as u32, Framebuffer::HEIGHT as u32);

    // Debug aid: NEXUS_FONT overrides the font family (e.g. "Segoe UI Emoji").
    let override_face: Option<Vec<u16>> = std::env::var("NEXUS_FONT")
        .ok()
        .map(|f| f.encode_utf16().chain(std::iter::once(0)).collect());
    let face = override_face.as_deref().unwrap_or(face);
    if std::env::var_os("NEXUS_DEBUG").is_some() {
        let name = String::from_utf16_lossy(&face[..face.iter().position(|&c| c == 0).unwrap_or(face.len())]);
        eprintln!("nexus-cli: DirectWrite device-context renderer, font \"{name}\"");
    }

    unsafe {
        let d3d = create_d3d_device().map_err(|e| err("D3D11CreateDevice", e))?;
        let dxgi: IDXGIDevice = d3d.cast().map_err(|e| err("IDXGIDevice", e))?;
        let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| err("D2D1CreateFactory", e))?;
        let d2d_device = d2d.CreateDevice(&dxgi).map_err(|e| err("ID2D1Factory1::CreateDevice", e))?;
        let ctx = d2d_device
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .map_err(|e| err("CreateDeviceContext", e))?;

        let bitmap = |options| D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: options,
            ..Default::default()
        };
        let size = D2D_SIZE_U { width: w, height: h };
        let target = ctx
            .CreateBitmap(size, None, 0, &bitmap(D2D1_BITMAP_OPTIONS_TARGET))
            .map_err(|e| err("CreateBitmap(target)", e))?;
        ctx.SetTarget(&target);

        let dwrite: IDWriteFactory =
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| err("DWriteCreateFactory", e))?;
        let format = dwrite
            .CreateTextFormat(
                PCWSTR(face.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.px_height as f32, // DIPs == pixels at 96 dpi
                windows::core::w!(""),
            )
            .map_err(|e| err("CreateTextFormat", e))?;
        let setup = || -> WinResult<()> {
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let sign = dwrite.CreateEllipsisTrimmingSign(&format)?;
            let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            format.SetTrimming(&trimming, &sign)
        };
        setup().map_err(|e| err("text format setup", e))?;

        let c = |v: u8| v as f32 / 255.0;
        let color = |Rgb(r, g, b)| D2D1_COLOR_F { r: c(r), g: c(g), b: c(b), a: 1.0 };
        let brush = ctx.CreateSolidColorBrush(&color(style.fg), None).map_err(|e| err("CreateSolidColorBrush", e))?;

        let wide: Vec<u16> = text.encode_utf16().collect();
        let r = style.rect;
        let layout = D2D_RECT_F {
            left: r.x as f32,
            top: r.y as f32,
            right: (r.x + r.w) as f32,
            bottom: (r.y + r.h) as f32,
        };
        ctx.BeginDraw();
        ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        ctx.DrawText(
            &wide,
            &format,
            &layout,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        ctx.EndDraw(None, None).map_err(|e| err("EndDraw", e))?;
        ctx.SetTarget(None);

        // Read back through a CPU-readable staging bitmap.
        let staging = ctx
            .CreateBitmap(size, None, 0, &bitmap(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW))
            .map_err(|e| err("CreateBitmap(staging)", e))?;
        staging.CopyFromBitmap(None, &target, None).map_err(|e| err("CopyFromBitmap", e))?;
        let mapped = staging.Map(D2D1_MAP_OPTIONS_READ).map_err(|e| err("Map", e))?;
        let row_bytes = Framebuffer::STRIDE;
        let dst = layer.data_mut();
        for y in 0..h as usize {
            let src = std::slice::from_raw_parts(mapped.bits.add(y * mapped.pitch as usize), row_bytes);
            dst[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
        }
        let _ = staging.Unmap();
    }
    Ok(layer)
}
