//! Pictures: turning image files into page contents.

use koko_mupdf::{Document, Matrix, Obj, Result};

use crate::edits::new_page;

/// A page that consists of one picture. It gets the natural size of the picture, but never more than a sheet
/// of the given size in the better of both directions.
pub(crate) fn picture_page<'d>(doc: &'d Document, data: &[u8], sheet: [f32; 2]) -> Result<Obj<'d>> {
    let (image, info) = doc.add_image(data)?;
    // A camera held sideways stores the picture lying on its side and notes how to turn it.
    let lies = info.orientation.a == 0.0;
    let pixels = [info.width as f32, info.height as f32];
    let natural = [pixels[0] * 72.0 / info.xres.max(1) as f32, pixels[1] * 72.0 / info.yres.max(1) as f32];
    let [width, height] = if lies { [natural[1], natural[0]] } else { natural };
    let (long, short) = (sheet[0].max(sheet[1]), sheet[0].min(sheet[1]));
    let limit = if width > height { [long, short] } else { [short, long] };
    let fit = (limit[0] / width).min(limit[1] / height).min(1.0);
    let size = [width * fit, height * fit];

    let m = placement(&info.orientation, size);
    let content = format!("q {} {} {} {} {} {} cm /Im0 Do Q", m.a, m.b, m.c, m.d, m.e, m.f);
    let page = new_page(doc, size, &content)?;
    let images = doc.new_dict()?;
    images.set("Im0", &image)?;
    page.get("Resources").expect("just created").set("XObject", &images)?;
    Ok(page)
}

/// Matrix that fills a rectangle of this size at the origin with a picture. `orientation` refers to a unit
/// square with y down, PDF has y up.
pub(crate) fn placement(orientation: &Matrix, [width, height]: [f32; 2]) -> Matrix {
    let flip = |height: f32| Matrix { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: 0.0, f: height };
    flip(1.0).then(orientation).then(&Matrix::scale(width, height)).then(&flip(height))
}
