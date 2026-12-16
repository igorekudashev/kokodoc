//! Pictures on a page: adding, moving, replacing and removing them.

use std::ops::Range;

use kokodoc_mupdf::{DisplayList, Document, Error, Matrix, Obj, Rect, Result};

use super::edit::{
    Editor, add_resource, append_edits, contains, matrix, outside, scope_resources, scope_resources_for_writing,
};
use super::model::*;

const UNIT: Rect = Rect::new(0.0, 0.0, 1.0, 1.0);

fn degenerate() -> Error {
    Error::new("the page uses a degenerate transform")
}

/// `q <m> cm <draw> Q`
fn drawn_with(m: &Matrix, draw: &[u8]) -> Vec<u8> {
    let mut out = b"q ".to_vec();
    matrix(&mut out, m);
    out.extend_from_slice(b"cm ");
    out.extend_from_slice(draw);
    out.extend_from_slice(b" Q");
    out
}

impl Editor {
    /// Draws a new picture above everything else. `place` maps the unit square to page space.
    pub fn add_picture(
        &mut self,
        doc: &Document,
        index: usize,
        page: &PageModel,
        picture: &Obj,
        place: &Matrix,
    ) -> Result<()> {
        let name = self.picture_name(doc, page, 0, picture)?;
        let edits = self.drawn_at_end(page, 0, place, format!("/{name} Do").as_bytes())?;
        self.write_scope(doc, index, page, 0, edits)
    }

    /// Moves, scales or turns a picture.
    pub fn place_picture(
        &mut self,
        doc: &Document,
        index: usize,
        page: &PageModel,
        number: usize,
        place: &Matrix,
    ) -> Result<()> {
        let image = &page.images[number];
        let draw = page.scopes[image.scope].data[image.range.clone()].to_vec();
        let mut edits = self.redrawn(page, image, place, &draw)?;
        if let Some(face) = &image.backdrop {
            let movement = face
                .parent
                .then(&image.matrix.invert().ok_or_else(degenerate)?)
                .then(place)
                .then(&face.parent.invert().ok_or_else(degenerate)?);
            face.move_with(&mut edits, &movement);
        }
        self.write_scope(doc, index, page, image.scope, edits)
    }

    /// Puts another picture in the place of an existing one.
    pub fn replace_picture(
        &mut self,
        doc: &Document,
        index: usize,
        page: &PageModel,
        number: usize,
        picture: &Obj,
        place: &Matrix,
    ) -> Result<()> {
        let image = &page.images[number];
        let name = self.picture_name(doc, page, image.scope, picture)?;
        let mut edits = self.redrawn(page, image, place, format!("/{name} Do").as_bytes())?;
        if let Some(face) = &image.backdrop {
            face.remove(&mut edits);
        }
        self.write_scope(doc, index, page, image.scope, edits)?;
        forget_picture(doc, page, number)
    }

    /// A picture at another place, drawn without the rest of the page.
    pub fn picture_alone(
        &self,
        doc: &Document,
        page: &PageModel,
        number: usize,
        place: &Matrix,
        to_view: &Matrix,
    ) -> Result<DisplayList> {
        let image = &page.images[number];
        let draw = &page.scopes[image.scope].data[image.range.clone()];
        let mut drawn = drawn_with(place, draw);
        if let Some(face) = &image.backdrop {
            let at = face.parent.then(&image.matrix.invert().ok_or_else(degenerate)?).then(place);
            drawn.push(b' ');
            drawn.extend(drawn_with(&at, &face.preview));
        }
        doc.content_list(&drawn, &scope_resources(doc, page, image.scope)?, to_view)
    }

    pub fn remove_picture(&mut self, doc: &Document, index: usize, page: &PageModel, number: usize) -> Result<()> {
        let image = &page.images[number];
        let mut edits = vec![(image.range.clone(), Vec::new())];
        if let Some(face) = &image.backdrop {
            face.remove(&mut edits);
        }
        self.write_scope(doc, index, page, image.scope, edits)?;
        forget_picture(doc, page, number)
    }

    fn picture_name(&self, doc: &Document, page: &PageModel, scope: usize, picture: &Obj) -> Result<String> {
        let resources = scope_resources_for_writing(doc, page, scope)?;
        add_resource(doc, &resources, "XObject", "KkIm", picture)
    }

    /// Replaces the operation of a picture, so that it appears at another place.
    fn redrawn(
        &self,
        page: &PageModel,
        image: &PlacedImage,
        place: &Matrix,
        draw: &[u8],
    ) -> Result<Vec<(Range<usize>, Vec<u8>)>> {
        let bounds = place.apply_rect(&UNIT);
        let back = image.matrix.invert().ok_or_else(degenerate)?;
        // A block that draws nothing but this picture moves as a whole, with its clipping.
        let alone = |b: &usize| page.blocks[*b].paints == 1;
        let mut lone = image.block.filter(alone);
        while let Some(outer) = lone.and_then(|b| page.blocks[b].parent).filter(alone) {
            lone = Some(outer);
        }
        if let Some(block) = lone.map(|b| &page.blocks[b]).filter(|b| contains(&b.clip, &bounds)) {
            let movement = block.ctm.then(&back).then(place);
            let movement = movement.then(&block.ctm.invert().ok_or_else(degenerate)?);
            let mut out = Vec::new();
            matrix(&mut out, &movement);
            out.extend_from_slice(b"cm");
            let start = block.range.start;
            return Ok(vec![(start..start, out), (image.range.clone(), draw.to_vec())]);
        }
        if contains(&image.clip, &bounds) {
            return Ok(vec![(image.range.clone(), drawn_with(&place.then(&back), draw))]);
        }
        // The picture leaves an area that is clipped: draw it outside.
        let removed = (image.range.clone(), Vec::new());
        if let Some((position, ctm)) = outside(page, image.block, &bounds) {
            let m = place.then(&ctm.invert().ok_or_else(degenerate)?);
            return Ok(vec![removed, (position..position, drawn_with(&m, draw))]);
        }
        let mut edits = self.drawn_at_end(page, image.scope, place, draw)?;
        edits.push(removed);
        Ok(edits)
    }

    fn drawn_at_end(
        &self,
        page: &PageModel,
        scope: usize,
        place: &Matrix,
        draw: &[u8],
    ) -> Result<Vec<(Range<usize>, Vec<u8>)>> {
        append_edits(page, scope, |out, to_user| out.extend(drawn_with(&place.then(to_user), draw)))
    }
}

/// Takes a picture that is no longer drawn out of the resources: otherwise it would stay in the file.
fn forget_picture(doc: &Document, page: &PageModel, number: usize) -> Result<()> {
    let image = &page.images[number];
    let others = page.images.iter().enumerate().filter(|(i, _)| *i != number);
    let used = others.into_iter().any(|(_, i)| i.scope == image.scope && i.name == image.name);
    let Some(name) = image.name.as_ref().filter(|_| !used && !page.truncated) else { return Ok(()) };
    // Forms have been replaced by copies, which are not in the model; they keep their resources.
    if !matches!(page.scopes[image.scope].kind, ScopeKind::Page { .. }) {
        return Ok(());
    }
    // Pages often share their resources: this one gets its own.
    let object = doc.object(page.object)?;
    let Some(resources) = object.get_inheritable("Resources") else { return Ok(()) };
    let Some(pictures) = resources.get("XObject") else { return Ok(()) };
    let (resources, pictures) = (resources.copy()?, pictures.copy()?);
    pictures.remove(name)?;
    resources.set("XObject", &pictures)?;
    object.set("Resources", &resources)
}
