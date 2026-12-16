//! Pictures: turning image files into objects of a document.
//!
//! JPEG, JPEG 2000, fax and JBIG2 data is stored unchanged by MuPDF. PNG is the same: its compressed data fits
//! into a PDF as it is, unless the picture is transparent or interlaced; then it is packed again. WebP, which
//! PDF does not know, becomes JPEG or PNG.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use kokodoc_mupdf::{Document, Error, Matrix, Obj, Result};

use crate::edits::{io_message, new_page};

/// Where a picture comes from.
#[derive(Clone, Debug)]
pub enum PictureSource {
    File(PathBuf),
    /// Contents of a picture file.
    Data(Arc<Vec<u8>>),
    /// Red, green, blue and opacity of every point, for example from the clipboard.
    Pixels {
        width: u32,
        height: u32,
        rgba: Arc<Vec<u8>>,
    },
}

type OfficePicture = (Arc<Vec<u8>>, &'static str, [u32; 2]);

impl PictureSource {
    /// Office packages store image files. Encode clipboard pixels and WebP as PNG.
    pub(crate) fn office_picture(self, bad: fn() -> Error) -> Result<OfficePicture> {
        let bytes = match self {
            PictureSource::File(path) => Arc::new(std::fs::read(path).map_err(|_| bad())?),
            PictureSource::Data(data) => data,
            PictureSource::Pixels { width, height, rgba } => {
                let mut data = Vec::new();
                {
                    let mut encoder = png::Encoder::new(&mut data, width, height);
                    encoder.set_color(png::ColorType::Rgba);
                    encoder.set_depth(png::BitDepth::Eight);
                    encoder.write_header().map_err(|_| bad())?.write_image_data(&rgba).map_err(|_| bad())?;
                }
                Arc::new(data)
            }
        };
        let bytes = if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes.as_slice())).map_err(|_| bad())?;
            let (w, h) = decoder.dimensions();
            let len = decoder.output_buffer_size().filter(|n| *n <= 256 << 20).ok_or_else(bad)?;
            let mut pixels = vec![0; len];
            decoder.read_image(&mut pixels).map_err(|_| bad())?;
            let mut out = Vec::new();
            let mut encoder = png::Encoder::new(&mut out, w, h);
            encoder.set_color(if decoder.has_alpha() { png::ColorType::Rgba } else { png::ColorType::Rgb });
            encoder.write_header().map_err(|_| bad())?.write_image_data(&pixels).map_err(|_| bad())?;
            Arc::new(out)
        } else {
            bytes
        };
        let ext = if bytes.starts_with(b"\x89PNG") {
            "png"
        } else if bytes.starts_with(b"\xff\xd8") {
            "jpg"
        } else if bytes.starts_with(b"BM") {
            "bmp"
        } else if bytes.starts_with(b"GIF") {
            "gif"
        } else if bytes.starts_with(b"II*") || bytes.starts_with(b"MM\0*") {
            "tiff"
        } else {
            return Err(bad());
        };
        let [w, h] = kokodoc_mupdf::Drawing::new()?.image(&Matrix::IDENTITY, &bytes).map_err(|_| bad())?;
        if w == 0 || h == 0 {
            return Err(bad());
        }

        Ok((bytes, ext, [w, h]))
    }

    /// Adds the picture to a document.
    pub(crate) fn embed<'d>(&self, doc: &'d Document) -> Result<Embedded<'d>> {
        match self {
            Self::Data(data) => embed(doc, data),
            Self::Pixels { width, height, rgba } => {
                let object = add_pixels(doc, *width, *height, rgba, 4, false)?;
                let size = [*width as f32 * 0.75, *height as f32 * 0.75];
                Ok(Embedded { object, size, orientation: Matrix::IDENTITY })
            }
            Self::File(path) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let data = std::fs::read(path).map_err(|e| Error::new(io_message("cannot open file", &e)));
                data.and_then(|data| embed(doc, &data)).map_err(|e| Error::new(format!("{name}: {}", e.message)))
            }
        }
    }
}

/// A picture inside a document, not drawn anywhere yet.
pub(crate) struct Embedded<'d> {
    pub object: Obj<'d>,
    /// Natural size in points, when it stands upright.
    pub size: [f32; 2],
    /// Turns the stored picture upright; unit square with y down.
    orientation: Matrix,
}

impl Embedded<'_> {
    /// Matrix that fills a rectangle of this size at the origin with the picture, y up.
    pub fn filling(&self, [width, height]: [f32; 2]) -> Matrix {
        let flip = |height: f32| Matrix { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: 0.0, f: height };
        flip(1.0).then(&self.orientation).then(&Matrix::scale(width, height)).then(&flip(height))
    }
}

/// Size that fits into a sheet, in the better of both directions, and is never larger than natural.
pub(crate) fn fitting([width, height]: [f32; 2], sheet: [f32; 2]) -> [f32; 2] {
    let (long, short) = (sheet[0].max(sheet[1]), sheet[0].min(sheet[1]));
    let limit = if width > height { [long, short] } else { [short, long] };
    let fit = (limit[0] / width).min(limit[1] / height).min(1.0);
    [width * fit, height * fit]
}

/// Adds a picture file to a document.
pub(crate) fn embed<'d>(doc: &'d Document, data: &[u8]) -> Result<Embedded<'d>> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return embed_png(doc, data);
    }
    if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return embed_webp(doc, data);
    }
    let (object, info) = doc.add_image(data)?;
    // A camera held sideways stores the picture lying on its side and notes how to turn it.
    let lies = info.orientation.a == 0.0;
    let width = info.width as f32 * 72.0 / info.xres.max(1) as f32;
    let height = info.height as f32 * 72.0 / info.yres.max(1) as f32;
    let size = if lies { [height, width] } else { [width, height] };
    Ok(Embedded { object, size, orientation: info.orientation })
}

/// A page that consists of one picture.
pub(crate) fn picture_page<'d>(doc: &'d Document, data: &[u8], sheet: [f32; 2]) -> Result<Obj<'d>> {
    let picture = embed(doc, data)?;
    let size = fitting(picture.size, sheet);
    let m = picture.filling(size);
    let content = format!("q {} {} {} {} {} {} cm /Im0 Do Q", m.a, m.b, m.c, m.d, m.e, m.f);
    let page = new_page(doc, size, &content)?;
    let images = doc.new_dict()?;
    images.set("Im0", &picture.object)?;
    page.get("Resources").expect("just created").set("XObject", &images)?;
    Ok(page)
}

// ---- PNG ----

/// The parts of a PNG file that matter here.
#[derive(Default)]
struct PngFile<'a> {
    width: u32,
    height: u32,
    depth: u8,
    color_type: u8,
    interlaced: bool,
    palette: &'a [u8],
    has_transparency: bool,
    /// Dots per inch.
    resolution: Option<(f32, f32)>,
    data: Vec<u8>,
}

impl<'a> PngFile<'a> {
    fn parse(file: &'a [u8]) -> Option<Self> {
        let mut png = Self::default();
        let mut rest = file.get(8..)?;
        while rest.len() >= 12 {
            let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
            let kind = &rest[4..8];
            let body = rest.get(8..8 + length)?;
            let number = |at: usize| Some(u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?));
            match kind {
                b"IHDR" => {
                    (png.width, png.height) = (number(0)?, number(4)?);
                    (png.depth, png.color_type) = (*body.get(8)?, *body.get(9)?);
                    png.interlaced = *body.get(12)? != 0;
                }
                b"PLTE" => png.palette = body,
                b"tRNS" => png.has_transparency = true,
                b"pHYs" if body.get(8) == Some(&1) => {
                    let inches = |per_meter: u32| per_meter as f32 * 0.0254;
                    png.resolution = Some((inches(number(0)?), inches(number(4)?))).filter(|r| r.0 > 1.0 && r.1 > 1.0);
                }
                b"IDAT" => png.data.extend_from_slice(body),
                b"IEND" => break,
                _ => {}
            }
            rest = rest.get(12 + length..)?;
        }
        (png.width > 0 && png.height > 0 && !png.data.is_empty()).then_some(png)
    }

    fn colors(&self) -> u32 {
        if self.color_type == 2 { 3 } else { 1 }
    }

    /// Adds the picture with its compressed data as it is.
    fn add<'d>(&self, doc: &'d Document) -> Result<Obj<'d>> {
        let int = |v: u32| doc.new_int(i64::from(v));
        let dict = doc.new_dict()?;
        dict.set("Type", &doc.new_name("XObject")?)?;
        dict.set("Subtype", &doc.new_name("Image")?)?;
        dict.set("Width", &int(self.width)?)?;
        dict.set("Height", &int(self.height)?)?;
        dict.set("BitsPerComponent", &int(u32::from(self.depth))?)?;
        let space = match self.color_type {
            2 => doc.new_name("DeviceRGB")?,
            3 => {
                let space = doc.new_array()?;
                space.push(&doc.new_name("Indexed")?)?;
                space.push(&doc.new_name("DeviceRGB")?)?;
                space.push(&int((self.palette.len() / 3).max(1) as u32 - 1)?)?;
                space.push(&doc.new_string(self.palette)?)?;
                space
            }
            _ => doc.new_name("DeviceGray")?,
        };
        dict.set("ColorSpace", &space)?;
        dict.set("Filter", &doc.new_name("FlateDecode")?)?;
        let parameters = doc.new_dict()?;
        for (key, value) in [
            ("Predictor", 15),
            ("Colors", self.colors()),
            ("BitsPerComponent", u32::from(self.depth)),
            ("Columns", self.width),
        ] {
            parameters.set(key, &int(value)?)?;
        }
        dict.set("DecodeParms", &parameters)?;
        doc.add_stream(&self.data, Some(&dict), true)
    }
}

fn bad_picture() -> Error {
    Error::new("the picture is damaged")
}

fn embed_png<'d>(doc: &'d Document, data: &[u8]) -> Result<Embedded<'d>> {
    let png = PngFile::parse(data).ok_or_else(bad_picture)?;
    let resolution = png.resolution.unwrap_or((96.0, 96.0));
    let size = [png.width as f32 * 72.0 / resolution.0, png.height as f32 * 72.0 / resolution.1];
    let simple = !png.interlaced && !png.has_transparency && matches!(png.color_type, 0 | 2 | 3);
    if simple && (png.color_type != 3 || !png.palette.is_empty()) {
        return Ok(Embedded { object: png.add(doc)?, size, orientation: Matrix::IDENTITY });
    }

    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| bad_picture())?;
    let mut pixels = vec![0; reader.output_buffer_size().ok_or_else(bad_picture)?];
    let frame = reader.next_frame(&mut pixels).map_err(|_| bad_picture())?;
    pixels.truncate(frame.buffer_size());
    let object = add_pixels(doc, frame.width, frame.height, &pixels, frame.color_type.samples(), false)?;
    Ok(Embedded { object, size, orientation: Matrix::IDENTITY })
}

/// Packs samples the way PNG does.
fn pack(width: u32, height: u32, samples: &[u8], gray: bool) -> Result<Vec<u8>> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, width, height);
    encoder.set_color(if gray { png::ColorType::Grayscale } else { png::ColorType::Rgb });
    encoder.set_compression(png::Compression::Balanced);
    let mut writer = encoder.write_header().map_err(|_| bad_picture())?;
    writer.write_image_data(samples).map_err(|_| bad_picture())?;
    writer.finish().map_err(|_| bad_picture())?;
    Ok(file)
}

/// Adds raw samples: 1 and 3 channels without, 2 and 4 with transparency. `photo` allows small losses.
pub(crate) fn add_pixels<'d>(
    doc: &'d Document,
    width: u32,
    height: u32,
    pixels: &[u8],
    channels: usize,
    photo: bool,
) -> Result<Obj<'d>> {
    let colors = if channels > 2 { 3 } else { 1 };
    let plain: Vec<u8>;
    let samples = if channels == colors {
        pixels
    } else {
        plain = pixels.chunks_exact(channels).flat_map(|p| &p[..colors]).copied().collect();
        &plain
    };
    let object = if photo && colors == 3 {
        doc.add_image(&kokodoc_mupdf::encode_jpeg(samples, width, height, 92)?)?.0
    } else {
        PngFile::parse(&pack(width, height, samples, colors == 1)?).ok_or_else(bad_picture)?.add(doc)?
    };
    if channels != colors {
        let alpha: Vec<u8> = pixels.chunks_exact(channels).map(|p| p[colors]).collect();
        if alpha.iter().any(|&a| a != 255) {
            let mask = PngFile::parse(&pack(width, height, &alpha, true)?).ok_or_else(bad_picture)?.add(doc)?;
            object.set("SMask", &mask)?;
        }
    }
    Ok(object)
}

// ---- WebP ----

fn embed_webp<'d>(doc: &'d Document, data: &[u8]) -> Result<Embedded<'d>> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(|_| bad_picture())?;
    let (width, height) = decoder.dimensions();
    let mut pixels = vec![0; decoder.output_buffer_size().ok_or_else(bad_picture)?];
    decoder.read_image(&mut pixels).map_err(|_| bad_picture())?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let object = add_pixels(doc, width, height, &pixels, channels, decoder.is_lossy())?;
    let size = [width as f32 * 0.75, height as f32 * 0.75];
    Ok(Embedded { object, size, orientation: Matrix::IDENTITY })
}
