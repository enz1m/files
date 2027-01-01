// What the first bytes of a JPEG say about it, and the small picture that
// phones and cameras store there.

use image::metadata::Orientation;

pub(crate) struct JpegHead<'a> {
    // As the picture is shown, so after turning it.
    pub(crate) size: (u32, u32),
    pub(crate) orientation: Orientation,
    // Stored the way the photo is, so it has to be turned as well.
    pub(crate) small: Option<&'a [u8]>,
}

impl<'a> JpegHead<'a> {
    // `bytes` may end anywhere after the Exif block.
    pub(crate) fn read(bytes: &'a [u8]) -> Option<Self> {
        if !bytes.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let (mut raw, mut size) = (None, None);
        let mut at = 2;
        while let Some(&[0xff, marker, high, low]) = bytes.get(at..at + 4) {
            let end = at + 2 + usize::from(u16::from_be_bytes([high, low]));
            let Some(segment) = bytes.get(at + 4..end) else {
                break;
            };
            match marker {
                0xe1 if raw.is_none() => raw = segment.strip_prefix(b"Exif\0\0"),
                0xc4 | 0xc8 | 0xcc => {}
                0xc0..=0xcf => {
                    let side = |at| {
                        let bytes = *segment.get(at..)?.first_chunk()?;
                        Some(u32::from(u16::from_be_bytes(bytes)))
                    };
                    size = side(3).zip(side(1));
                    break;
                }
                0xda => break,
                _ => {}
            }
            at = end;
        }
        let exif = raw.map(Exif);
        // Some phones and cameras store much else before the picture.
        let (width, height) = size.or_else(|| exif.as_ref()?.size())?;
        let orientation = raw
            .and_then(Orientation::from_exif_chunk)
            .unwrap_or(Orientation::NoTransforms);
        let turned = matches!(
            orientation,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        );
        Some(Self {
            size: if turned {
                (height, width)
            } else {
                (width, height)
            },
            orientation,
            small: exif.and_then(|exif| exif.small()),
        })
    }
}

struct Exif<'a>(&'a [u8]);

impl<'a> Exif<'a> {
    fn short(&self, at: usize) -> Option<usize> {
        let bytes = *self.0.get(at..)?.first_chunk()?;
        Some(usize::from(if self.0.starts_with(b"II") {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }))
    }

    fn long(&self, at: usize) -> Option<usize> {
        let bytes = *self.0.get(at..)?.first_chunk()?;
        usize::try_from(if self.0.starts_with(b"II") {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
        .ok()
    }

    fn value(&self, directory: usize, tag: usize) -> Option<usize> {
        let entry = (0..self.short(directory)?)
            .map(|index| directory + 2 + 12 * index)
            .find(|entry| self.short(*entry) == Some(tag))?;
        if self.short(entry + 2)? == 3 {
            self.short(entry + 8)
        } else {
            self.long(entry + 8)
        }
    }

    fn size(&self) -> Option<(u32, u32)> {
        let camera = self.value(self.long(4)?, 0x8769)?;
        let side = |tag| u32::try_from(self.value(camera, tag)?).ok();
        side(0xa002).zip(side(0xa003))
    }

    // The JPEG that the second directory points to.
    fn small(&self) -> Option<&'a [u8]> {
        let first = self.long(4)?;
        let second = self.long(first + 2 + 12 * self.short(first)?)?;
        let start = self.value(second, 0x201)?;
        let end = start.checked_add(self.value(second, 0x202)?)?;
        let picture = self.0.get(start..end)?;
        picture.starts_with(&[0xff, 0xd8]).then_some(picture)
    }
}
