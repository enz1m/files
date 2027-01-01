// Freedesktop cache identity includes URI and mtime; decoded previews share a byte-bounded LRU.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use enzui_core::decode_limits::DecodeLimits;
use enzui_security::secure_dir::SecureRoot;
use enzui_security::tempstage::RootTempStage;
use iced::widget::image::Handle;

use crate::jpeg_head::JpegHead;
use crate::private_data::ThumbnailNestedRoots;

// Maximum encoded image bytes accepted before the static decoder runs.
pub(crate) const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
// Encoded-size ceiling for PDFs, the preview's: Poppler parses the whole
// document in memory. Videos have none: preroll deadlines and decoded-pixel
// limits bound them.
pub(crate) const MAX_PDF_SOURCE_BYTES: u64 = crate::preview_pdf::MAX_BYTES;
// Memory budget for decoded previews, about four hundred 128-pixel previews;
// evicted ones reload from the disk cache.
pub(crate) const PREVIEW_CACHE_BYTES: usize = 24 * 1024 * 1024;
// Freedesktop `normal`, `large` and `x-large` thumbnails fit within these squares.
pub(crate) const SIZES: [u32; 3] = [NORMAL_SIZE, 256, 512];
pub(crate) const NORMAL_SIZE: u32 = 128;
// Stands for the picture inside a photo in place of a size. It can be older
// than the photo, so it is never saved and only shown until a real preview.
pub(crate) const SMALL_PICTURE: u32 = 0;
// The start of a JPEG that holds the longest Exif block and the size.
const JPEG_HEAD_BYTES: u64 = 68 * 1024;
// The bound for a dialog's one or two previews, sharp on scaled displays.
pub(crate) const LARGE_SIZE: u32 = 448;
// Maximum active blocking thumbnail workers, sized for video pipelines.
//
// Twelve 1080p posters took 1031/564/443/357 ms at caps 1/2/3/4, peaking at
// 52/105/157/208 MiB worker RSS; a fourth slot saves 86 ms for 51 MiB more.
pub(crate) const MAX_CONCURRENT_DECODES: usize = 3;
// Failure-cache generation; bump when eligibility or decoder support changes so
// old failure markers cannot suppress a newly supported format.
pub(crate) const FAILURE_CACHE_NAMESPACE: &str = "files-app-4";

/// Cached thumbnails older than this are removed when Files starts, as
/// GNOME's housekeeping does. They are made again when next needed.
const MAX_CACHE_AGE: std::time::Duration = std::time::Duration::from_secs(180 * 86_400);

const MAX_CACHE_BYTES: u64 = DecodeLimits::DEFAULT.max_encoded_bytes;

#[cfg(test)]
type FileReadHook = Box<dyn FnMut(&File)>;

#[cfg(test)]
thread_local! {
    // Deterministic race seams: fire between fstat and read, and between
    // open and read in the cache/source paths.
    static AFTER_FSTAT: std::cell::RefCell<Option<FileReadHook>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_CACHE_OPEN: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_SOURCE_OPEN: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

fn bounded_read(file: &mut File, limit: u64) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let pre_meta = file.metadata()?;
    if !pre_meta.file_type().is_file() {
        return Err(crate::i18n::tr("descriptor is not a regular file").into());
    }
    let len = pre_meta.len();
    if len > limit {
        return Err(crate::i18n::format(
            "files-file-is-len-bytes-limit-is-52617382",
            &[("len", (len).to_string()), ("limit", (limit).to_string())],
        )
        .into());
    }
    #[cfg(test)]
    AFTER_FSTAT.with(|cell| {
        if let Some(cb) = cell.borrow_mut().as_mut() {
            cb(file);
        }
    });
    let capacity = usize::try_from(len.saturating_add(1)).unwrap_or(usize::MAX);
    let mut buf = Vec::with_capacity(capacity);
    let sentinel = limit.saturating_add(1);
    let n = file.take(sentinel).read_to_end(&mut buf)? as u64;
    if n > limit {
        return Err(crate::i18n::format(
            "files-file-grew-past-limit-bytes-during-bfa502b7",
            &[("limit", (limit).to_string())],
        )
        .into());
    }
    let post_meta = file.metadata()?;
    if post_meta.len() != len
        || post_meta.mtime() != pre_meta.mtime()
        || post_meta.mtime_nsec() != pre_meta.mtime_nsec()
        || post_meta.ctime() != pre_meta.ctime()
        || post_meta.ctime_nsec() != pre_meta.ctime_nsec()
        || post_meta.ino() != pre_meta.ino()
        || post_meta.dev() != pre_meta.dev()
    {
        return Err(crate::i18n::tr("file changed during read").into());
    }
    if n != len {
        return Err(crate::i18n::format(
            "files-file-size-changed-during-read-expected-57701d19",
            &[("len", (len).to_string()), ("n", (n).to_string())],
        )
        .into());
    }
    Ok(buf)
}

fn open_source_nofollow(path: &Path) -> Result<File, Box<dyn std::error::Error>> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| -> Box<dyn std::error::Error> {
        crate::i18n::format(
            "files-open-source-nofollow-e-81a6a015",
            &[("e", (e).to_string())],
        )
        .into()
    })?;
    let file = File::from(fd);
    if !file.metadata()?.file_type().is_file() {
        return Err(crate::i18n::tr("source is not a regular file").into());
    }
    Ok(file)
}

// Verify that `path` still names the same regular, non-symlink inode as `file`.
fn source_identity_matches(path: &Path, file: &File) -> Result<bool, std::io::Error> {
    let held = file.metadata()?;
    let Ok(current) = std::fs::symlink_metadata(path) else {
        return Ok(false);
    };
    if current.file_type().is_symlink() || !current.file_type().is_file() {
        return Ok(false);
    }
    Ok(current.dev() == held.dev() && current.ino() == held.ino())
}

enum LoadError {
    Refusal(Box<dyn std::error::Error>),
    FailedBefore,
    DecodeFailed(Box<dyn std::error::Error>),
}

impl LoadError {
    fn is_decode_failure(&self) -> bool {
        matches!(self, Self::DecodeFailed(_))
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refusal(e) | Self::DecodeFailed(e) => e.fmt(f),
            Self::FailedBefore => crate::i18n::tr("a previous thumbnail attempt failed").fmt(f),
        }
    }
}

// Tells apart two states of one file, also within one second.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Version {
    modified: std::time::Duration,
    size: u64,
}

impl Version {
    pub(crate) fn new(modified: Option<SystemTime>, size: u64) -> Option<Self> {
        let modified = modified?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self { modified, size })
    }
}

// Identity attached to a request/result, used to reject stale replies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Stamp {
    pub(crate) path: PathBuf,
    pub(crate) version: Version,
}

impl Stamp {
    // The saved previews know whole seconds only.
    fn mtime(&self) -> u64 {
        self.version.modified.as_secs()
    }
}

// A completed thumbnail request. Failures are recorded so the same stamp is not
// rescheduled.
#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    pub(crate) stamp: Stamp,
    // The size in [`SIZES`] the preview was made for, or [`SMALL_PICTURE`].
    pub(crate) size: u32,
    pub(crate) result: Result<Handle, String>,
    // The file was read and is no picture, so trying again is no use.
    pub(crate) broken: bool,
}

// A queued request retains exactly the data needed by the blocking worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Request {
    pub(crate) stamp: Stamp,
    pub(crate) mime: String,
    pub(crate) size: u32,
    // Whether a smaller preview will do for now.
    pub(crate) quick: bool,
}

// The size in [`SIZES`] for a preview shown on `pixels` physical pixels. Films
// and documents take long to open, so they keep one size.
pub(crate) fn wanted_size(mime: &str, pixels: f32) -> u32 {
    let [normal, .., largest] = SIZES;
    if !mime.starts_with("image/") {
        return normal;
    }
    (SIZES.into_iter())
        .find(|size| *size as f32 >= pixels)
        .unwrap_or(largest)
}

// Whether this entry is eligible before any task is spawned.
pub(crate) fn eligible(_path: &Path, mime: &str, size: u64) -> bool {
    // Pure scheduling predicate: filesystem checks (including opt-out marker
    // reads) belong to the worker, especially when `path` is a network mount.
    match mime {
        mime if mime.starts_with("image/") => size <= MAX_SOURCE_BYTES,
        "application/pdf" => size <= MAX_PDF_SOURCE_BYTES,
        mime if mime.starts_with("video/") => true,
        _ => false,
    }
}

// Whether `.nomedia`, `.hidden` or `.no-thumbnails` in the containing directory
// opts the file out.
pub(crate) fn opted_out(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    [".nomedia", ".hidden", ".no-thumbnails"]
        .iter()
        .any(|name| parent.join(name).is_file())
}

pub(crate) fn stamp(path: PathBuf, modified: Option<SystemTime>, size: u64) -> Option<Stamp> {
    Version::new(modified, size).map(|version| Stamp { path, version })
}

// A cancelled ticket can leave a decoder running inside a codec. Hold the
// permit on the worker so the next visible tile wakes when it actually exits.
static DECODERS: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| {
    // Leave capacity for input and rendering on small systems.
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    tokio::sync::Semaphore::new((cpus / 2).clamp(1, MAX_CONCURRENT_DECODES))
});

pub(crate) async fn decode_visible(
    request: Request,
    cache: Option<Arc<ThumbnailNestedRoots>>,
) -> Outcome {
    let permit = DECODERS.acquire().await.expect("decoder pool stays open");
    crate::shell_work::run_cancellable(crate::shell_work::Pool::Background, move |cancelled| {
        let _permit = permit;
        load(request, cache, cancelled)
    })
    .await
}

// Decodes a preview up to [`LARGE_SIZE`] for a dialog, outside the shared cache.
pub(crate) async fn decode_large(request: Request) -> Outcome {
    let permit = DECODERS.acquire().await.expect("decoder pool stays open");
    crate::shell_work::run_cancellable(crate::shell_work::Pool::Background, move |cancelled| {
        let _permit = permit;
        load(request, None, cancelled)
    })
    .await
}

// Loads one thumbnail. `cancelled` turns true once the tile's task is aborted
// (scrolled away, folder left); a decode that has not begun by then is skipped.
pub(crate) fn load(
    request: Request,
    cache_roots: Option<Arc<ThumbnailNestedRoots>>,
    cancelled: &dyn Fn() -> bool,
) -> Outcome {
    if cancelled() {
        return Outcome {
            stamp: request.stamp,
            size: request.size,
            result: Err(crate::i18n::tr("Cancelled").to_owned()),
            broken: false,
        };
    }

    let loaded = load_inner(&request, cache_roots.as_deref(), cancelled);
    let Request { stamp, size, .. } = request;
    let (size, result) = match loaded {
        Ok((size, handle)) => (size, Ok(handle)),
        Err(error) => (size, Err(error)),
    };
    let broken = matches!(
        result,
        Err(LoadError::DecodeFailed(_) | LoadError::FailedBefore)
    );
    let result = result.map_err(|error| {
        if error.is_decode_failure()
            && !cancelled()
            && let Some(roots) = cache_roots.as_deref()
        {
            let _ = write_failure_cache(&stamp, roots);
        }
        error.to_string()
    });
    Outcome {
        stamp,
        size,
        result,
        broken,
    }
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), LoadError> {
    if cancelled() {
        return Err(LoadError::Refusal(crate::i18n::tr("Cancelled").into()));
    }
    Ok(())
}

fn load_inner(
    request: &Request,
    cache_roots: Option<&ThumbnailNestedRoots>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(u32, Handle), LoadError> {
    let (stamp, mime, bound) = (&request.stamp, request.mime.as_str(), request.size);
    if opted_out(&stamp.path) {
        return Err(LoadError::Refusal(
            crate::i18n::tr("thumbnailing disabled for this directory").into(),
        ));
    }
    let mut source_file = open_source_nofollow(&stamp.path).map_err(LoadError::Refusal)?;
    #[cfg(test)]
    AFTER_SOURCE_OPEN.with(|c| {
        if let Some(cb) = c.borrow_mut().as_mut() {
            cb();
        }
    });
    let source_meta = source_file
        .metadata()
        .map_err(|e| LoadError::Refusal(e.into()))?;
    let source_mtime = source_meta.mtime() as u64;
    if source_mtime != stamp.mtime() {
        return Err(LoadError::Refusal(
            crate::i18n::format(
                "files-source-mtime-changed-scheduled-now-source-58742c83",
                &[
                    ("arg0", stamp.mtime().to_string()),
                    ("source_mtime", (source_mtime).to_string()),
                ],
            )
            .into(),
        ));
    }
    if !eligible(&stamp.path, mime, source_meta.len()) {
        return Err(LoadError::Refusal(
            crate::i18n::tr("source type or size is not eligible for a thumbnail").into(),
        ));
    }
    let uri = file_uri(&stamp.path).map_err(LoadError::Refusal)?;
    if !source_identity_matches(&stamp.path, &source_file)
        .map_err(|e| LoadError::Refusal(e.into()))?
    {
        return Err(LoadError::Refusal(
            crate::i18n::tr("source replaced after open").into(),
        ));
    }
    if let Some(roots) = cache_roots {
        let name = cache_entry_name(&uri);
        let (smaller, enough): (Vec<_>, Vec<_>) =
            (SIZES.into_iter().zip(&roots.sizes)).partition(|(size, _)| *size < bound);
        let smaller = smaller.into_iter().rev().filter(|_| request.quick);
        let saved = (enough.into_iter().chain(smaller)).find_map(|(size, root)| {
            let image = mime.starts_with("image/");
            read_valid_cache_admitted(root, &name, &uri, stamp.mtime(), image, cancelled)
                .map(|handle| (size.min(bound), handle))
        });
        if let Some((size, handle)) = saved {
            check_cancelled(cancelled)?;
            if !source_identity_matches(&stamp.path, &source_file)
                .map_err(|e| LoadError::Refusal(e.into()))?
            {
                return Err(LoadError::Refusal(
                    crate::i18n::tr("source replaced during cache read").into(),
                ));
            }
            return thumbnail_handle(handle, size)
                .map(|handle| (size, handle))
                .map_err(LoadError::Refusal);
        }
        check_cancelled(cancelled)?;
        if cache_metadata_matches_admitted(&roots.failure, &name, &uri, stamp.mtime()) {
            return Err(LoadError::FailedBefore);
        }
    }
    check_cancelled(cancelled)?;
    if request.quick
        && mime == "image/jpeg"
        && let Some(handle) = small_picture(&source_file, cancelled)
        && source_identity_matches(&stamp.path, &source_file).unwrap_or(false)
    {
        return Ok((SMALL_PICTURE, handle));
    }
    check_cancelled(cancelled)?;
    let mut photo_size = None;
    let decoded = if mime.starts_with("image/") {
        let bytes = bounded_read(&mut source_file, MAX_SOURCE_BYTES).map_err(LoadError::Refusal)?;
        photo_size = JpegHead::read(&bytes).map(|head| head.size);
        let limits = DecodeLimits {
            max_encoded_bytes: MAX_SOURCE_BYTES,
            ..DecodeLimits::DEFAULT
        };
        decode_image_bytes(&bytes, &limits, photo_size.map(|_| bound), cancelled)
            .map_err(|e| LoadError::DecodeFailed(e.into()))?
    } else {
        decode_source(&stamp.path, mime, bound).map_err(|e| LoadError::DecodeFailed(e.into()))?
    };
    if !source_identity_matches(&stamp.path, &source_file)
        .map_err(|e| LoadError::Refusal(e.into()))?
    {
        return Err(LoadError::Refusal(
            crate::i18n::tr("source replaced before publish").into(),
        ));
    }
    check_cancelled(cancelled)?;
    let source_size = photo_size.or(match &decoded {
        Handle::Rgba { width, height, .. } => Some((*width, *height)),
        _ => None,
    });
    let handle = thumbnail_handle(decoded, bound).map_err(LoadError::DecodeFailed)?;
    check_cancelled(cancelled)?;
    let Handle::Rgba {
        width,
        height,
        pixels,
        ..
    } = &handle
    else {
        return Err(LoadError::DecodeFailed(
            crate::i18n::tr("thumbnail conversion did not return RGBA").into(),
        ));
    };
    if let Some(roots) = cache_roots
        && let Some(index) = SIZES.iter().position(|size| *size == bound)
    {
        let name = cache_entry_name(&uri);
        let _ = write_cache_admitted(
            &roots.sizes[index],
            &name,
            &uri,
            stamp.mtime(),
            source_size,
            *width,
            *height,
            pixels,
        );
    }
    Ok((bound, handle))
}

// A photo shrinks to `bound` while it is decoded, which skips most of the work.
fn decode_image_bytes(
    bytes: &[u8],
    limits: &DecodeLimits,
    bound: Option<u32>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Handle, String> {
    match bound {
        Some(side) => enzui_resources::decode_static_resized(bytes, limits, side, side, cancelled),
        None => enzui_resources::decode_static(bytes, limits, cancelled),
    }
    .map(|d| d.handle)
    .map_err(|e| e.to_string())
}

// The small picture at the start of a photo, turned like the photo. `None` if
// it has another shape.
fn small_picture(photo: &File, cancelled: &dyn Fn() -> bool) -> Option<Handle> {
    use rustix::fs::{Advice, fadvise};
    use std::os::unix::fs::FileExt;
    // Keeps the kernel from fetching more of the photo than this.
    let _ = fadvise(photo, 0, None, Advice::Random);
    let length = photo.metadata().ok()?.len().min(JPEG_HEAD_BYTES);
    let mut start = vec![0; usize::try_from(length).ok()?];
    let read = photo.read_exact_at(&mut start, 0);
    let _ = fadvise(photo, 0, None, Advice::Normal);
    read.ok()?;
    let head = JpegHead::read(&start)?;
    let limits = DecodeLimits {
        max_width: 640,
        max_height: 640,
        ..DecodeLimits::DEFAULT
    };
    let small = decode_image_bytes(head.small?, &limits, None, cancelled).ok()?;
    let Handle::Rgba {
        width,
        height,
        pixels,
        ..
    } = small
    else {
        return None;
    };
    let mut small =
        image::DynamicImage::from(image::RgbaImage::from_raw(width, height, pixels.to_vec())?);
    small.apply_orientation(head.orientation);
    let small = without_bars(small.into_rgba8(), head.size);
    let (width, height) = small.dimensions();
    (width.max(height) >= 96 && keeps_aspect((width, height), head.size))
        .then(|| Handle::from_rgba(width, height, small.into_raw()))
}

// Cameras fill a small picture of another shape than the photo with black.
fn without_bars(small: image::RgbaImage, photo: (u32, u32)) -> image::RgbaImage {
    let (width, height) = small.dimensions();
    let scale = (f64::from(width) / f64::from(photo.0)).min(f64::from(height) / f64::from(photo.1));
    let side = |photo: u32| (f64::from(photo) * scale) as u32;
    let (x, y) = ((width - side(photo.0)) / 2, (height - side(photo.1)) / 2);
    let in_bar = |(column, row, _): &(u32, u32, &image::Rgba<u8>)| {
        *column < x || *column >= width - x || *row < y || *row >= height - y
    };
    let (sum, count) = (small.enumerate_pixels().filter(in_bar))
        .flat_map(|(_, _, pixel)| &pixel.0[..3])
        .fold((0, 0), |(sum, count), value| {
            (sum + u32::from(*value), count + 1)
        });
    if count == 0 || sum / count > 16 {
        return small;
    }
    image::imageops::crop_imm(&small, x, y, width - 2 * x, height - 2 * y).to_image()
}

struct PosterPixels(enzui_services::document_preview::RenderedPreview);

impl AsRef<[u8]> for PosterPixels {
    fn as_ref(&self) -> &[u8] {
        self.0.pixels()
    }
}

fn decode_source(path: &Path, mime: &str, bound: u32) -> Result<Handle, String> {
    let mut limits = DecodeLimits::DEFAULT;
    if mime == "application/pdf" {
        // Twice the thumbnail size, so the downscale stays sharp.
        return crate::preview_pdf::render_at_width(path, 0, bound * 2).map(|page| page.image);
    }
    let rendered = if mime.starts_with("video/") {
        // Encoded film size does not predict preroll memory; the deadline and
        // decoded-pixel limits bound it.
        limits.max_encoded_bytes = u64::MAX;
        enzui_services::document_preview::video_poster_frame(
            path,
            std::time::Duration::ZERO,
            &limits,
        )
    } else {
        return Err(crate::i18n::format(
            "files-unsupported-thumbnail-mime-mime-53bd74a0",
            &[("mime", (mime).to_owned())],
        ));
    }
    .map_err(|error| error.to_string())?;
    Ok(Handle::from_rgba(
        rendered.width(),
        rendered.height(),
        iced_runtime::core::Bytes::from_owner(PosterPixels(rendered)),
    ))
}

fn thumbnail_handle(handle: Handle, bound: u32) -> Result<Handle, Box<dyn std::error::Error>> {
    let Handle::Rgba {
        width,
        height,
        ref pixels,
        ..
    } = handle
    else {
        return Err(crate::i18n::tr("decoder did not return RGBA").into());
    };
    let Fit::Resize {
        width: target_width,
        height: target_height,
    } = fit_inside(width, height, bound)
    else {
        return Ok(handle);
    };
    let rgba = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, pixels.as_ref())
        .ok_or_else(|| crate::i18n::tr("decoder returned an invalid RGBA buffer"))?;
    // Area sampling may alias near the source size, so use it for large reductions only.
    let thumb = if width / target_width >= 3 && height / target_height >= 3 {
        image::imageops::thumbnail(&rgba, target_width, target_height)
    } else {
        image::imageops::resize(
            &rgba,
            target_width,
            target_height,
            image::imageops::FilterType::Triangle,
        )
    };
    Ok(Handle::from_rgba(
        target_width,
        target_height,
        thumb.into_raw(),
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fit {
    Passthrough,
    Resize { width: u32, height: u32 },
}

fn fit_inside(width: u32, height: u32, bound: u32) -> Fit {
    if width <= bound && height <= bound {
        return Fit::Passthrough;
    }
    if width >= height {
        let scaled =
            (u64::from(height) * u64::from(bound) + u64::from(width) / 2) / u64::from(width);
        Fit::Resize {
            width: bound,
            height: u32::try_from(scaled).unwrap_or(bound).max(1),
        }
    } else {
        let scaled =
            (u64::from(width) * u64::from(bound) + u64::from(height) / 2) / u64::from(height);
        Fit::Resize {
            width: u32::try_from(scaled).unwrap_or(bound).max(1),
            height: bound,
        }
    }
}

fn file_uri(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::ffi::OsStrExt;
    const PATH_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'`')
        .add(b'{')
        .add(b'}');
    let canonical = path.canonicalize()?;
    let encoded = percent_encoding::percent_encode(canonical.as_os_str().as_bytes(), PATH_SEGMENT);
    Ok(format!("file://{encoded}"))
}

pub(crate) fn cache_entry_name(uri: &str) -> OsString {
    OsString::from(format!("{:x}.png", md5::compute(uri.as_bytes())))
}

fn cache_metadata_matches_admitted(root: &SecureRoot, name: &OsStr, uri: &str, mtime: u64) -> bool {
    let Ok(mut file) = root.open_entry_read(name) else {
        return false;
    };
    let Ok(bytes) = bounded_read(&mut file, MAX_CACHE_BYTES) else {
        return false;
    };
    cache_png_metadata_matches(&bytes, uri, mtime)
}

fn read_valid_cache_admitted(
    root: &SecureRoot,
    name: &OsStr,
    uri: &str,
    mtime: u64,
    image: bool,
    cancelled: &dyn Fn() -> bool,
) -> Option<Handle> {
    let mut file = root.open_entry_read(name).ok()?;
    #[cfg(test)]
    AFTER_CACHE_OPEN.with(|c| {
        if let Some(cb) = c.borrow_mut().as_mut() {
            cb();
        }
    });
    let bytes = bounded_read(&mut file, MAX_CACHE_BYTES).ok()?;
    if !cache_png_metadata_matches(&bytes, uri, mtime) {
        return None;
    }
    // An image entry must say what it was made from and still have that
    // shape. Video and PDF entries are trusted as written: other apps share
    // them, and remaking one means decoding the film or the document.
    let source = if image {
        Some(cache_png_source_size(&bytes)?)
    } else {
        None
    };
    let decoded = enzui_resources::decode_static(&bytes, &DecodeLimits::DEFAULT, cancelled).ok()?;
    match (&decoded.handle, source) {
        (_, None) => Some(decoded.handle),
        (Handle::Rgba { width, height, .. }, Some(source))
            if keeps_aspect((*width, *height), source) =>
        {
            Some(decoded.handle)
        }
        _ => None,
    }
}

// The source size an entry was made from (`Thumb::Image::Width` and `Height`).
// Image entries without it are regenerated once, since some were squashed square.
fn cache_png_source_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .ok()?;
    let info = reader.info();
    let number = |key: &str| {
        info.uncompressed_latin1_text
            .iter()
            .find(|chunk| chunk.keyword == key)
            .and_then(|chunk| chunk.text.parse::<u32>().ok())
            .filter(|value| *value > 0)
    };
    Some((
        number("Thumb::Image::Width")?,
        number("Thumb::Image::Height")?,
    ))
}

// Whether a `thumb`-sized picture is `source` scaled, within the one pixel
// a rounded dimension can be off by.
fn keeps_aspect(thumb: (u32, u32), source: (u32, u32)) -> bool {
    let (tw, th) = (f64::from(thumb.0), f64::from(thumb.1));
    let (sw, sh) = (f64::from(source.0), f64::from(source.1));
    if tw <= 0.0 || th <= 0.0 {
        return false;
    }
    if sw >= sh {
        (th - tw * sh / sw).abs() <= 1.0
    } else {
        (tw - th * sw / sh).abs() <= 1.0
    }
}

fn cache_png_metadata_matches(bytes: &[u8], uri: &str, mtime: u64) -> bool {
    let Ok(reader) = png::Decoder::new(std::io::Cursor::new(bytes)).read_info() else {
        return false;
    };
    let info = reader.info();
    let text = |key: &str| {
        info.uncompressed_latin1_text
            .iter()
            .find(|chunk| chunk.keyword == key)
            .map(|chunk| chunk.text.as_str())
    };
    text("Thumb::URI") == Some(uri) && text("Thumb::MTime") == Some(&mtime.to_string())
}

#[allow(
    clippy::too_many_arguments,
    reason = "PNG metadata and pixel dimensions are checked together at publication"
)]
fn write_cache_admitted(
    root: &SecureRoot,
    name: &OsStr,
    uri: &str,
    mtime: u64,
    source_size: Option<(u32, u32)>,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut stage = RootTempStage::create(root, name)?;
    let mut bytes = Vec::with_capacity(rgba.len().saturating_add(4 * 1024));
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.add_text_chunk("Thumb::URI".into(), uri.into())?;
        encoder.add_text_chunk("Thumb::MTime".into(), mtime.to_string())?;
        if let Some((source_width, source_height)) = source_size {
            encoder.add_text_chunk("Thumb::Image::Width".into(), source_width.to_string())?;
            encoder.add_text_chunk("Thumb::Image::Height".into(), source_height.to_string())?;
        }
        encoder.add_text_chunk("Software".into(), "enzim-files".into())?;
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
        writer.finish()?;
    }
    stage.write_all(&bytes)?;
    stage.commit()?;
    Ok(())
}

fn write_failure_cache(
    stamp: &Stamp,
    roots: &ThumbnailNestedRoots,
) -> Result<(), Box<dyn std::error::Error>> {
    let uri = file_uri(&stamp.path)?;
    let name = cache_entry_name(&uri);
    write_cache_admitted(
        &roots.failure,
        &name,
        &uri,
        stamp.mtime(),
        None,
        1,
        1,
        &[0, 0, 0, 0],
    )
}

/// Removes stale entries from Files' thumbnail roots on a background thread.
pub(crate) fn spawn_prune(roots: Arc<ThumbnailNestedRoots>) {
    let _ = std::thread::Builder::new()
        .name("files-thumbnail-prune".into())
        .spawn(move || {
            let now = SystemTime::now();
            for root in roots.sizes.iter().chain([&roots.failure]) {
                let _ = prune_stale(root, now);
            }
        });
}

/// Unlinks `.png` entries last written before `now - MAX_CACHE_AGE` and
/// returns how many were removed.
pub(crate) fn prune_stale(root: &SecureRoot, now: SystemTime) -> std::io::Result<usize> {
    let Ok(cutoff) = now
        .checked_sub(MAX_CACHE_AGE)
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
    else {
        return Ok(0);
    };
    let cutoff = i128::try_from(cutoff.as_nanos()).unwrap_or(i128::MAX);
    let mut removed = 0;
    for entry in root.entry_names()? {
        if entry.mtime_nanos < cutoff
            && Path::new(&entry.name).extension() == Some(OsStr::new("png"))
            && root.unlink_entry(&entry.name).is_ok()
        {
            removed += 1;
        }
    }
    Ok(removed)
}

#[test]
fn the_picture_inside_a_photo_is_turned_and_never_saved() {
    // Dark on the left, bright on the right, with black bars of this height.
    let jpeg = |width, height, bar| {
        let picture = image::RgbImage::from_fn(width, height, |x, y| {
            let inside = (bar..height - bar).contains(&y);
            image::Rgb([if x < width / 2 { 40 } else { 230 } * u8::from(inside); 3])
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        picture
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();
        bytes.into_inner()
    };
    let small = jpeg(160, 120, 7);
    // To be shown turned a quarter to the right. The second directory holds
    // the place and length of the small picture.
    let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
    exif.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\x1a\0\0\0\x02\0");
    exif.extend(b"\x01\x02\x04\0\x01\0\0\0\x38\0\0\0\x02\x02\x04\0\x01\0\0\0");
    exif.extend(u32::try_from(small.len()).unwrap().to_le_bytes());
    exif.extend([0; 4]);
    exif.extend(small);
    let photo = jpeg(1600, 1067, 0);
    let mut bytes = photo[..2].to_vec();
    bytes.extend([0xff, 0xe1]);
    bytes.extend(u16::try_from(exif.len() + 2).unwrap().to_be_bytes());
    bytes.extend(exif);
    bytes.extend(&photo[2..]);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.jpg");
    std::fs::write(&path, bytes).unwrap();
    let cache = dir.path().join("cache");
    std::fs::create_dir(&cache).unwrap();
    let roots = crate::private_data::AppPrivateRoots::new(None, Some(cache))
        .resolve_thumbnail_cache()
        .nested_roots("test")
        .map(Arc::new);
    let look = |quick| {
        let request = Request {
            stamp: stamp(path.clone(), path.metadata().unwrap().modified().ok(), 0).unwrap(),
            mime: "image/jpeg".into(),
            size: 256,
            quick,
        };
        let outcome = load(request, roots.clone(), &|| false);
        let Ok(Handle::Rgba {
            width,
            height,
            pixels,
            ..
        }) = outcome.result
        else {
            panic!("{outcome:?}");
        };
        let last = pixels.len() - 4;
        assert!(
            (25..60).contains(&pixels[0]) && pixels[last] > 190,
            "dark is at the top"
        );
        (outcome.size, width, height)
    };
    assert_eq!(look(true), (SMALL_PICTURE, 106, 160));
    assert_eq!(look(true), (SMALL_PICTURE, 106, 160));
    assert_eq!(look(false), (256, 171, 256));
    assert_eq!(look(true), (256, 171, 256));
}

#[test]
fn a_picture_inside_a_photo_gives_way_when_the_photo_cannot_be_shown() {
    use crate::{App, Msg, model, services};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.jpg");
    std::fs::write(&path, "photo").unwrap();
    let (mut app, _task) = App::new();
    app.model.cwd = dir.path().into();
    app.model.entries = services::read_directory(dir.path()).unwrap().into();
    app.model.refresh_visible_provider();
    let modified = path.metadata().unwrap().modified().ok();
    let mut answer = |size, result, broken| {
        let stamp = stamp(path.clone(), modified, 5).unwrap();
        let _ = app.nav_thumbnail_loaded(Msg::ThumbnailLoaded(Outcome {
            stamp,
            size,
            result,
            broken,
        }));
        app.model.thumbnails.get(&path).cloned()
    };
    let small = || Ok(Handle::from_rgba(1, 1, vec![0; 4]));
    let shown = |state| match state {
        Some(model::ThumbnailState::Ready { size, .. }) => Some(size),
        _ => None,
    };
    answer(SMALL_PICTURE, small(), false);
    let unread = answer(256, Err("unreadable for now".into()), false);
    assert_eq!(shown(unread), Some(SMALL_PICTURE));
    let broken = answer(256, Err("no picture".into()), true);
    assert!(matches!(broken, Some(model::ThumbnailState::Failed(_))));
}
