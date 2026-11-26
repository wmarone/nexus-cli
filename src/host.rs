//! The services the application offers plugin instances: text rendering and
//! `request_render`. Both may be called from any thread.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, Sender, SyncSender};

use nexus_plugin_api as api;
use nexus_plugin_api::{Canvas, ErrorBuffer, HostContext, Status, Str, TextRequest};

use crate::error::PlatformError;
use crate::framebuffer::{self, Rect, Rgb};
use crate::instance::Mailbox;
use crate::text::{TextLayer, TextRasterizer, TextStyle};

/// Tallest text a plugin may ask for. The display is 48 px tall.
const MAX_TEXT_PX: u32 = 256;

struct Job {
    text: String,
    style: TextStyle,
    reply: SyncSender<Result<TextLayer, PlatformError>>,
}

/// A handle to the thread that draws text for plugins. The system's renderer
/// is only ever used on that thread, whichever thread is asking.
#[derive(Clone)]
pub struct TextService(Sender<Job>);

impl TextService {
    /// Start the thread. `make` runs on it.
    pub fn start<R: TextRasterizer>(
        make: impl FnOnce() -> Result<R, PlatformError> + Send + 'static,
    ) -> io::Result<TextService> {
        let (sender, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new().name("plugin-text".into()).spawn(move || {
            let mut renderer = make();
            for job in jobs {
                let result = match &mut renderer {
                    // A panic must not end the service for every plugin.
                    Ok(r) => catch_unwind(AssertUnwindSafe(|| r.draw(&job.text, &job.style)))
                        .unwrap_or_else(|_| Err(PlatformError::Font("the text renderer panicked".into()))),
                    Err(e) => Err(PlatformError::Font(e.to_string())),
                };
                // The asker may be gone; there is nobody to tell.
                let _ = job.reply.send(result);
            }
        })?;
        Ok(TextService(sender))
    }
}

impl TextRasterizer for TextService {
    fn draw(&mut self, text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError> {
        let gone = || PlatformError::Font("the text service has stopped".into());
        let (reply, answer) = mpsc::sync_channel(1);
        let job = Job { text: text.to_string(), style: style.clone(), reply };
        self.0.send(job).map_err(|_| gone())?;
        answer.recv().map_err(|_| gone())?
    }
}

/// What a [`HostContext`] pointer really points to.
struct Context {
    text: TextService,
    mailbox: Arc<Mailbox>,
}

/// The `Host` for one instance. It is never freed, so a plugin that wrongly
/// uses it after `shutdown` still finds it there.
pub fn services(text: TextService, mailbox: Arc<Mailbox>) -> &'static api::Host {
    let context: &'static Context = Box::leak(Box::new(Context { text, mailbox }));
    Box::leak(Box::new(api::Host {
        interface_version: api::INTERFACE_VERSION,
        context: std::ptr::from_ref(context).cast_mut().cast(),
        request_render,
        draw_text,
    }))
}

/// # Safety
/// `context` must be null or come from [`services`].
unsafe fn context<'a>(context: *mut HostContext) -> Option<&'a Context> {
    // SAFETY: guaranteed by the caller; the context is never freed or changed.
    unsafe { context.cast::<Context>().as_ref() }
}

unsafe extern "C" fn request_render(raw: *mut HostContext) {
    // A panic here would end the process.
    let _ = catch_unwind(|| {
        // SAFETY: the plugin passes back the context it was given.
        if let Some(c) = unsafe { context(raw) } {
            c.mailbox.request_render();
        }
    });
}

unsafe extern "C" fn draw_text(
    raw: *mut HostContext,
    request: *const TextRequest,
    canvas: *mut Canvas,
    error: *mut ErrorBuffer,
) -> Status {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the plugin passes back its context, and pointers that are
        // valid for this call.
        unsafe {
            let context = context(raw).ok_or("draw_text: null context")?;
            let request = request.as_ref().ok_or("draw_text: null request")?;
            let canvas = canvas.as_mut().ok_or("draw_text: null canvas")?;
            draw(&mut context.text.clone(), request, canvas)
        }
    }))
    .unwrap_or_else(|_| Err("the application failed while drawing text".into()));
    match outcome {
        Ok(()) => Status::OK,
        Err(message) => {
            // SAFETY: as above.
            unsafe { write_error(error, &message) };
            Status::ERROR
        }
    }
}

/// # Safety
/// The pointers inside `request` and `canvas` must be valid as the interface
/// requires.
unsafe fn draw(text: &mut TextService, request: &TextRequest, canvas: &mut Canvas) -> Result<(), String> {
    // SAFETY: guaranteed by the caller.
    let (words, font) = unsafe { (borrowed(request.text)?, borrowed(request.font)?) };
    if !(1..=MAX_TEXT_PX).contains(&request.px_height) {
        return Err(format!("draw_text: px_height {} is outside 1..={MAX_TEXT_PX}", request.px_height));
    }
    let expected = (canvas.width as usize)
        .checked_mul(canvas.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or("draw_text: canvas is too large")?;
    if canvas.len != expected || (expected > 0 && canvas.pixels.is_null()) {
        return Err("draw_text: canvas length does not match its width and height".into());
    }
    let rect = request.rect;
    // Text is laid out on a display-sized layer, at its top left corner.
    let (w, h) = (rect.width.min(api::MAX_WIDTH), rect.height.min(api::MAX_HEIGHT));
    if words.is_empty() || w == 0 || h == 0 || expected == 0 {
        return Ok(());
    }
    let style = TextStyle {
        fg: Rgb(request.color.r, request.color.g, request.color.b),
        px_height: request.px_height,
        font: (!font.is_empty()).then(|| font.to_string()),
        rect: Rect { x: 0, y: 0, w: w as usize, h: h as usize },
        ..TextStyle::default()
    };
    let layer = text.draw(words, &style).map_err(|e| e.to_string())?;
    // SAFETY: the length was checked above; the plugin owns the buffer.
    let pixels = unsafe { std::slice::from_raw_parts_mut(canvas.pixels, canvas.len) };
    // Centred on the rect, which matters only if it is larger than the layer.
    let left = u64::from(rect.x) + u64::from((rect.width - w) / 2);
    let top = u64::from(rect.y) + u64::from((rect.height - h) / 2);
    let across = u64::from(canvas.width).saturating_sub(left).min(w.into()) as usize;
    let down = u64::from(canvas.height).saturating_sub(top).min(h.into()) as usize;
    for y in 0..down {
        let from = y * api::MAX_WIDTH as usize * 4;
        let to = ((top as usize + y) * canvas.width as usize + left as usize) * 4;
        if across > 0 {
            framebuffer::blend_premultiplied(&mut pixels[to..to + across * 4], &layer.data()[from..from + across * 4]);
        }
    }
    Ok(())
}

/// # Safety
/// A non-empty `s` must be valid for reads for `'a`.
unsafe fn borrowed<'a>(s: Str) -> Result<&'a str, String> {
    if s.len == 0 {
        return Ok("");
    }
    if s.ptr.is_null() {
        return Err("draw_text: null text".into());
    }
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
    std::str::from_utf8(bytes).map_err(|_| "draw_text: text is not UTF-8".into())
}

/// Copy as much of `message` as fits, cut at a character boundary.
///
/// # Safety
/// `error` must be null or point to a valid [`ErrorBuffer`].
unsafe fn write_error(error: *mut ErrorBuffer, message: &str) {
    // SAFETY: guaranteed by the caller; `data` has room for `capacity` bytes.
    unsafe {
        let Some(buffer) = error.as_mut() else { return };
        if buffer.data.is_null() {
            return;
        }
        let mut n = message.len().min(buffer.capacity);
        while !message.is_char_boundary(n) {
            n -= 1;
        }
        std::ptr::copy_nonoverlapping(message.as_ptr(), buffer.data, n);
        buffer.len = n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fills the whole rect it is given with opaque white.
    struct Block;
    impl TextRasterizer for Block {
        fn draw(&mut self, text: &str, style: &TextStyle) -> Result<TextLayer, PlatformError> {
            if text == "boom" {
                panic!("boom");
            }
            let mut layer = TextLayer::transparent();
            let r = style.rect;
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    layer.data_mut()[(y * 640 + x) * 4..][..4].fill(255);
                }
            }
            Ok(layer)
        }
    }

    fn str_of(s: &str) -> Str {
        Str { ptr: s.as_ptr(), len: s.len() }
    }

    /// Ask for `text` in `rect` on a `width` x `height` canvas, through the
    /// `Host` a plugin would get. Returns the status, error and canvas.
    fn ask(text: &str, px: u32, rect: api::Rect, width: u32, height: u32) -> (Status, String, Vec<u8>) {
        let service = TextService::start(|| Ok(Block)).unwrap();
        let host = services(service, Arc::new(Mailbox::default()));
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut canvas = Canvas { pixels: pixels.as_mut_ptr(), len: pixels.len(), width, height };
        let request = TextRequest {
            text: str_of(text),
            font: str_of(""),
            px_height: px,
            color: api::Rgb { r: 1, g: 2, b: 3 },
            rect,
        };
        let mut message = [0u8; 128];
        let mut error = ErrorBuffer { data: message.as_mut_ptr(), capacity: message.len(), len: 0 };
        // SAFETY: every pointer refers to a live local.
        let status = unsafe { (host.draw_text)(host.context, &request, &mut canvas, &mut error) };
        let message = String::from_utf8_lossy(&message[..error.len]).into_owned();
        (status, message, pixels)
    }

    fn lit(pixels: &[u8], width: usize) -> Vec<(usize, usize)> {
        pixels.chunks(4).enumerate().filter(|(_, p)| p[3] != 0).map(|(i, _)| (i % width, i / width)).collect()
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> api::Rect {
        api::Rect { x, y, width, height }
    }

    #[test]
    fn only_pixels_inside_both_the_rect_and_the_canvas_change() {
        let (status, _, p) = ask("hi", 20, rect(2, 1, 3, 2), 8, 4);
        assert_eq!(status, Status::OK);
        assert_eq!(lit(&p, 8), [(2, 1), (3, 1), (4, 1), (2, 2), (3, 2), (4, 2)]);
        let (status, _, p) = ask("hi", 20, rect(6, 3, 100, 100), 8, 4);
        assert_eq!(status, Status::OK);
        assert!(lit(&p, 8).iter().all(|&(x, y)| x >= 6 && y >= 3), "{:?}", lit(&p, 8));
        let (status, _, p) = ask("hi", 20, rect(900, 900, 10, 10), 8, 4);
        assert_eq!((status, lit(&p, 8).len()), (Status::OK, 0));
        let (status, _, p) = ask("hi", 20, rect(u32::MAX, u32::MAX, u32::MAX, u32::MAX), 8, 4);
        assert_eq!((status, lit(&p, 8).len()), (Status::OK, 0));
    }

    #[test]
    fn failures_are_reported_and_the_service_survives() {
        let (status, message, _) = ask("hi", 0, rect(0, 0, 4, 4), 4, 4);
        assert_eq!(status, Status::ERROR);
        assert!(message.contains("px_height 0"), "{message}");
        let service = TextService::start(|| Ok(Block)).unwrap();
        let mut service = service;
        let style = TextStyle::default();
        assert!(service.draw("boom", &style).is_err());
        assert!(service.draw("fine", &style).is_ok());
        let mut broken = TextService::start(|| Err::<Block, _>(PlatformError::Font("no fonts".into()))).unwrap();
        assert!(matches!(broken.draw("x", &style), Err(PlatformError::Font(m)) if m.contains("no fonts")));
    }
}
