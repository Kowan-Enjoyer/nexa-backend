//! Images → one PDF, one image per page. A pure function over files on disk,
//! with no HTTP, so it can be tested directly.
//!
//! For each image, one at a time (buffers are dropped before the next):
//! 1. Read the header and refuse images over the pixel limit before decoding
//!    (a few-KB PNG can claim 20000 × 20000 pixels).
//! 2. Decode, then turn it upright using its EXIF orientation.
//! 3. Flatten transparency onto white and convert to 8-bit RGB.
//! 4. Embed JPEG sources as JPEG (`DCTDecode`, quality 90) so the PDF stays
//!    about as large as the photos, and PNG sources losslessly (`FlateDecode`)
//!    so screenshots stay crisp.
//! 5. Size the page to A4 width with the image's aspect ratio, no margins.

use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};

use image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits, RgbImage,
    codecs::jpeg::JpegEncoder, metadata::Orientation,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};

/// A4 width in points.
const PAGE_WIDTH: f32 = 595.0;
/// The largest page side PDF readers accept (200 inches).
const MAX_PAGE_SIDE: f32 = 14_400.0;
const JPEG_QUALITY: u8 = 90;
const ZLIB_LEVEL: u8 = 6;
const IMAGE_NAME: Name<'static> = Name(b"Im0");

/// Room for later options (A4/Letter pages, margins) without changing the
/// function signature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImagePdfOptions {
    pub page_fit: PageFit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PageFit {
    /// A4 width, height from the image's aspect ratio.
    #[default]
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    Jpeg,
    Png,
}

#[derive(Debug, Clone)]
pub struct SourceImage {
    pub path: PathBuf,
    pub format: SourceFormat,
}

#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// Image `index` (0-based) is damaged or not really an image.
    #[error("image {index} could not be decoded")]
    Unreadable { index: usize },
    /// Image `index` has more pixels than allowed. `size` is known when the
    /// header could be read.
    #[error("image {index} is too large")]
    TooLarge {
        index: usize,
        size: Option<(u32, u32)>,
    },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Converts `sources`, in order, into a PDF.
pub fn images_to_pdf(
    sources: &[SourceImage],
    options: &ImagePdfOptions,
    max_pixels: u64,
) -> Result<Vec<u8>, ConvertError> {
    let PageFit::Auto = options.page_fit;

    let catalog_id = Ref::new(1);
    let tree_id = Ref::new(2);
    // Per image: page, content stream, image XObject.
    let ids = |index: usize| {
        let base = 3 + 3 * i32::try_from(index).expect("file count is small");
        (Ref::new(base), Ref::new(base + 1), Ref::new(base + 2))
    };

    let mut pdf = Pdf::new();
    pdf.catalog(catalog_id).pages(tree_id);
    let page_ids: Vec<Ref> = (0..sources.len()).map(|i| ids(i).0).collect();
    pdf.pages(tree_id)
        .kids(page_ids.iter().copied())
        .count(i32::try_from(sources.len()).expect("file count is small"));

    for (index, source) in sources.iter().enumerate() {
        let (page_id, content_id, image_id) = ids(index);
        let image = load_rgb(&source.path, source.format, max_pixels).map_err(|err| match err {
            LoadError::TooLarge(size) => ConvertError::TooLarge { index, size },
            LoadError::Unreadable => ConvertError::Unreadable { index },
            LoadError::Other(err) => ConvertError::Other(err),
        })?;
        let (width, height) = image.dimensions();
        let (filter, data) = encode(&image, source.format)?;
        drop(image);

        let mut xobject = pdf.image_xobject(image_id, &data);
        xobject.filter(filter);
        xobject.width(i32::try_from(width).map_err(anyhow::Error::from)?);
        xobject.height(i32::try_from(height).map_err(anyhow::Error::from)?);
        xobject.color_space().device_rgb();
        xobject.bits_per_component(8);
        xobject.finish();
        drop(data);

        let (page_width, page_height) = page_size(width, height);
        let mut content = Content::new();
        content.save_state();
        content.transform([page_width, 0.0, 0.0, page_height, 0.0, 0.0]);
        content.x_object(IMAGE_NAME);
        content.restore_state();
        pdf.stream(content_id, &content.finish());

        let mut page = pdf.page(page_id);
        page.media_box(Rect::new(0.0, 0.0, page_width, page_height));
        page.parent(tree_id);
        page.contents(content_id);
        page.resources().x_objects().pair(IMAGE_NAME, image_id);
        page.finish();
    }

    Ok(pdf.finish())
}

/// Page size in points: A4 width and the image's aspect ratio, scaled down
/// as a whole if the page would be taller than PDF allows.
pub(crate) fn page_size(width: u32, height: u32) -> (f32, f32) {
    let ratio = height as f32 / width as f32;
    let mut page_width = PAGE_WIDTH;
    let mut page_height = PAGE_WIDTH * ratio;
    if page_height > MAX_PAGE_SIDE {
        page_width = MAX_PAGE_SIDE / ratio;
        page_height = MAX_PAGE_SIDE;
    }
    (page_width.max(1.0), page_height.max(1.0))
}

#[derive(Debug)]
pub(crate) enum LoadError {
    TooLarge(Option<(u32, u32)>),
    Unreadable,
    Other(anyhow::Error),
}

impl From<ImageError> for LoadError {
    fn from(err: ImageError) -> Self {
        match err {
            ImageError::Limits(_) => Self::TooLarge(None),
            ImageError::IoError(err) => Self::Other(err.into()),
            _ => Self::Unreadable,
        }
    }
}

/// Decodes one image, upright and as 8-bit RGB on white.
pub(crate) fn load_rgb(
    path: &Path,
    format: SourceFormat,
    max_pixels: u64,
) -> Result<RgbImage, LoadError> {
    let file = File::open(path).map_err(|err| {
        LoadError::Other(anyhow::anyhow!("could not open {}: {err}", path.display()))
    })?;
    let format = match format {
        SourceFormat::Jpeg => ImageFormat::Jpeg,
        SourceFormat::Png => ImageFormat::Png,
    };
    let mut reader = ImageReader::with_format(BufReader::new(file), format);
    let mut limits = Limits::default();
    // Enough for the largest allowed image at 16 bits per channel with alpha.
    limits.max_alloc = Some(max_pixels.saturating_mul(8));
    reader.limits(limits);

    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(LoadError::TooLarge(Some((width, height))));
    }
    // Broken EXIF data shouldn't make an otherwise fine photo fail.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(flatten_onto_white(image))
}

/// PDF image XObjects have no simple alpha for this use; a transparent PNG
/// would otherwise render black.
fn flatten_onto_white(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for pixel in rgba.pixels() {
        let alpha = u16::from(pixel[3]);
        for channel in &pixel.0[..3] {
            let blended = (u16::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255;
            rgb.push(u8::try_from(blended).unwrap_or(u8::MAX));
        }
    }
    RgbImage::from_raw(width, height, rgb).expect("buffer matches dimensions")
}

fn encode(image: &RgbImage, format: SourceFormat) -> anyhow::Result<(Filter, Vec<u8>)> {
    Ok(match format {
        SourceFormat::Jpeg => {
            let mut data = Vec::new();
            image.write_with_encoder(JpegEncoder::new_with_quality(&mut data, JPEG_QUALITY))?;
            (Filter::DctDecode, data)
        }
        SourceFormat::Png => (
            Filter::FlateDecode,
            compress_to_vec_zlib(image.as_raw(), ZLIB_LEVEL),
        ),
    })
}

#[cfg(test)]
mod tests {
    use image::{ImageBuffer, Luma, Rgb, Rgba};

    use super::*;

    const MAX_PIXELS: u64 = 50_000_000;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn png_bytes(image: &DynamicImage) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A JPEG whose pixels are stored 40 wide × 20 tall, with an EXIF
    /// orientation tag (6 = rotate 90° clockwise to display).
    fn jpeg_with_orientation(orientation: u16) -> Vec<u8> {
        let mut exif = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        exif.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0, 0, 0, 1]);
        exif.extend_from_slice(&orientation.to_be_bytes());
        exif.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut out = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
        encoder.add_exif_metadata(&exif).unwrap();
        let pixels = vec![200_u8; 40 * 20 * 3];
        encoder
            .encode(&pixels, 40, 20, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        out
    }

    #[test]
    fn page_keeps_the_aspect_ratio_at_a4_width() {
        assert_eq!(page_size(1000, 1000), (595.0, 595.0));
        let (w, h) = page_size(3000, 4000);
        assert_eq!(w, 595.0);
        assert!((h - 793.33).abs() < 0.01, "{h}");
        let (w, h) = page_size(4000, 3000);
        assert_eq!(w, 595.0);
        assert!((h - 446.25).abs() < 0.01, "{h}");
    }

    #[test]
    fn very_tall_pages_are_scaled_down_as_a_whole() {
        let (w, h) = page_size(100, 10_000);
        assert_eq!(h, MAX_PAGE_SIDE);
        assert!((w - 144.0).abs() < 0.01, "{w}");
        assert!((h / w - 100.0).abs() < 0.01, "aspect ratio kept");
    }

    #[test]
    fn phone_photos_come_out_upright() {
        let dir = tempfile::tempdir().unwrap();
        let rotated = write(dir.path(), "a.jpg", &jpeg_with_orientation(6));
        let image = load_rgb(&rotated, SourceFormat::Jpeg, MAX_PIXELS).unwrap();
        assert_eq!(image.dimensions(), (20, 40), "portrait after rotation");

        let plain = write(dir.path(), "b.jpg", &jpeg_with_orientation(1));
        let image = load_rgb(&plain, SourceFormat::Jpeg, MAX_PIXELS).unwrap();
        assert_eq!(image.dimensions(), (40, 20));
    }

    #[test]
    fn transparency_becomes_white() {
        let dir = tempfile::tempdir().unwrap();
        let mut rgba = ImageBuffer::from_pixel(4, 4, Rgba([0_u8, 0, 0, 0]));
        rgba.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        rgba.put_pixel(1, 0, Rgba([0, 0, 255, 128]));
        let path = write(
            dir.path(),
            "alpha.png",
            &png_bytes(&DynamicImage::ImageRgba8(rgba)),
        );
        let image = load_rgb(&path, SourceFormat::Png, MAX_PIXELS).unwrap();
        assert_eq!(
            image.get_pixel(3, 3),
            &Rgb([255, 255, 255]),
            "transparent → white"
        );
        assert_eq!(image.get_pixel(0, 0), &Rgb([255, 0, 0]), "opaque unchanged");
        assert_eq!(
            image.get_pixel(1, 0),
            &Rgb([127, 127, 255]),
            "half → blended"
        );
    }

    #[test]
    fn grayscale_and_16_bit_pngs_become_8_bit_rgb() {
        let dir = tempfile::tempdir().unwrap();
        let gray = DynamicImage::ImageLuma8(ImageBuffer::from_pixel(3, 2, Luma([100_u8])));
        let path = write(dir.path(), "gray.png", &png_bytes(&gray));
        let image = load_rgb(&path, SourceFormat::Png, MAX_PIXELS).unwrap();
        assert_eq!(image.get_pixel(0, 0), &Rgb([100, 100, 100]));

        let deep =
            DynamicImage::ImageRgb16(ImageBuffer::from_pixel(3, 2, Rgb([65535_u16, 0, 32896])));
        let path = write(dir.path(), "deep.png", &png_bytes(&deep));
        let image = load_rgb(&path, SourceFormat::Png, MAX_PIXELS).unwrap();
        assert_eq!(image.get_pixel(0, 0), &Rgb([255, 0, 128]));
    }

    #[test]
    fn cmyk_jpegs_are_converted_to_rgb() {
        let dir = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        // Pure cyan in CMYK (Adobe JPEGs store CMYK inverted; the encoder
        // handles that).
        let pixels: Vec<u8> = std::iter::repeat_n([255_u8, 0, 0, 0], 8 * 8)
            .flatten()
            .collect();
        jpeg_encoder::Encoder::new(&mut out, 95)
            .encode(&pixels, 8, 8, jpeg_encoder::ColorType::Cmyk)
            .unwrap();
        let path = write(dir.path(), "cmyk.jpg", &out);
        let image = load_rgb(&path, SourceFormat::Jpeg, MAX_PIXELS).unwrap();
        let Rgb([r, g, b]) = *image.get_pixel(4, 4);
        assert!(r < 60 && g > 180 && b > 180, "cyan, got {r} {g} {b}");
    }

    #[test]
    fn refuses_huge_images_from_the_header_alone() {
        let dir = tempfile::tempdir().unwrap();
        let image = DynamicImage::ImageLuma8(ImageBuffer::from_pixel(100, 50, Luma([0_u8])));
        let path = write(dir.path(), "big.png", &png_bytes(&image));
        assert!(matches!(
            load_rgb(&path, SourceFormat::Png, 4_999),
            Err(LoadError::TooLarge(Some((100, 50))))
        ));
        assert!(load_rgb(&path, SourceFormat::Png, 5_000).is_ok());
    }

    #[test]
    fn damaged_images_are_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let jpeg = jpeg_with_orientation(1);
        let truncated = write(dir.path(), "cut.jpg", &jpeg[..jpeg.len() / 2]);
        assert!(matches!(
            load_rgb(&truncated, SourceFormat::Jpeg, MAX_PIXELS),
            Err(LoadError::Unreadable)
        ));
        let garbage = write(dir.path(), "x.png", b"\x89PNG\r\n\x1a\nnot really");
        assert!(matches!(
            load_rgb(&garbage, SourceFormat::Png, MAX_PIXELS),
            Err(LoadError::Unreadable)
        ));
    }

    #[test]
    fn builds_one_page_per_image_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let sources = [
            SourceImage {
                path: write(dir.path(), "1.jpg", &jpeg_with_orientation(6)),
                format: SourceFormat::Jpeg,
            },
            SourceImage {
                path: write(
                    dir.path(),
                    "2.png",
                    &png_bytes(&DynamicImage::ImageRgb8(ImageBuffer::from_pixel(
                        30,
                        10,
                        Rgb([1_u8, 2, 3]),
                    ))),
                ),
                format: SourceFormat::Png,
            },
        ];
        let pdf = images_to_pdf(&sources, &ImagePdfOptions::default(), MAX_PIXELS).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(text.contains("/Count 2"));
        assert!(text.contains("/DCTDecode"));
        assert!(text.contains("/FlateDecode"));
        // Portrait photo first (595 × 1190), then the 3:1 PNG (595 × 198.33).
        let boxes: Vec<&str> = text
            .match_indices("/MediaBox [")
            .map(|(i, _)| &text[i..i + 30])
            .collect();
        assert!(boxes[0].contains("595 1190"), "{boxes:?}");
        assert!(boxes[1].contains("595 198.3"), "{boxes:?}");
    }

    #[test]
    fn reports_which_image_failed() {
        let dir = tempfile::tempdir().unwrap();
        let good = write(dir.path(), "ok.jpg", &jpeg_with_orientation(1));
        let bad = write(dir.path(), "bad.jpg", b"\xFF\xD8\xFFnope");
        let sources = [
            SourceImage {
                path: good,
                format: SourceFormat::Jpeg,
            },
            SourceImage {
                path: bad,
                format: SourceFormat::Jpeg,
            },
        ];
        let err = images_to_pdf(&sources, &ImagePdfOptions::default(), MAX_PIXELS).unwrap_err();
        assert!(
            matches!(err, ConvertError::Unreadable { index: 1 }),
            "{err:?}"
        );
    }
}
