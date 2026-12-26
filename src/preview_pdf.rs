// Read-only Poppler previews, matching Reader's renderer. Native objects never
// cross the blocking worker; each request retains one bounded page raster.
use enzui_core::decode_limits::DecodeLimits;
use std::{io::Read, path::Path, sync::Mutex};

pub(crate) const MAX_BYTES: u64 = 64 * 1024 * 1024;
// The width preview pages are rasterised at.
const PREVIEW_WIDTH: u32 = 1000;
static POPPLER: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Page {
    pub(crate) index: u32,
    pub(crate) count: u32,
    pub(crate) image: iced::widget::image::Handle,
}

pub(crate) fn render(path: &Path, index: u32) -> Result<Page, String> {
    render_at_width(path, index, PREVIEW_WIDTH)
}

// Renders page `index` no wider than `width`; thumbnails use this too, since
// Poppler ships with the app and Pdfium does not.
pub(crate) fn render_at_width(path: &Path, index: u32, width: u32) -> Result<Page, String> {
    let file = crate::services::open_regular_file(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.len() > MAX_BYTES {
        return Err(crate::i18n::tr("PDF exceeds the 64 MiB preview limit").into());
    }
    if !meta.is_file() {
        return Err(crate::i18n::tr("Choose a regular PDF file").into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(crate::i18n::tr("PDF exceeds the 64 MiB preview limit").into());
    }
    let _lock = POPPLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let doc = poppler::Document::from_bytes(&glib::Bytes::from_owned(bytes), None)
        .map_err(|e| e.to_string())?;
    let count = doc.n_pages().max(0) as u32;
    if index >= count {
        return Err(crate::i18n::tr("PDF page is unavailable").into());
    }
    let page = doc
        .page(index as i32)
        .ok_or_else(|| crate::i18n::tr("PDF page is unavailable").to_owned())?;
    let (w, h) = page.size();
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || w > 1e7 || h > 1e7 {
        return Err(crate::i18n::tr("Invalid PDF page dimensions").into());
    }
    let target = enzui_services::document_preview::plan_raster_target(
        width,
        (w * 1024.0).round().max(1.0) as u64,
        (h * 1024.0).round().max(1.0) as u64,
        &DecodeLimits::DEFAULT,
    )
    .map_err(|e| e.to_string())?;
    let width = target.width();
    let height = target.height();
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, width as i32, height as i32)
            .map_err(|e| e.to_string())?;
    {
        let ctx = cairo::Context::new(&surface).map_err(|e| e.to_string())?;
        ctx.set_source_rgb(1.0, 1.0, 1.0);
        ctx.paint().map_err(|e| e.to_string())?;
        ctx.scale(f64::from(width) / w, f64::from(height) / h);
        page.render(&ctx);
    }
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|e| e.to_string())?;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        for pixel in data[y * stride..y * stride + width as usize * 4]
            .as_chunks::<4>()
            .0
        {
            let argb = u32::from_ne_bytes(*pixel);
            rgba.extend_from_slice(&[(argb >> 16) as u8, (argb >> 8) as u8, argb as u8, 255]);
        }
    }
    Ok(Page {
        index,
        count,
        image: iced::widget::image::Handle::from_rgba(width, height, rgba),
    })
}
