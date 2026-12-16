//! Editing in reading order. Paragraph IDs remain stable across insertions.
//! Only split and join change the index. Ordinary keystrokes replace one Arc.
use super::{
    Book, Paragraph, Style, bad_edit,
    cursor::{Cursor, Pos, Selection, Styling},
    edit::copy,
    styles::Fonts,
};
use crate::content::fonts::face_id;
use kokodoc_mupdf::{Result, sysfont::system_fonts};
use std::{ops::Range, sync::Arc};

pub(super) struct Order {
    pub ids: Vec<usize>,
    ranks: Vec<usize>,
    starts: Vec<usize>,
}

pub(super) struct Splice {
    at: usize,
    before: Vec<usize>,
    after: Vec<usize>,
}

impl Order {
    pub fn new(len: usize) -> Self {
        Self { ids: (0..len).collect(), ranks: (0..len).collect(), starts: (0..=len).collect() }
    }

    pub fn index(&self, id: usize) -> Option<usize> {
        self.ranks.get(id).copied().filter(|&i| i != usize::MAX)
    }

    pub fn span(&self, range: Range<usize>) -> Range<usize> {
        self.starts[range.start]..self.starts[range.end]
    }

    pub fn parts(&self, owner: usize) -> &[usize] {
        &self.ids[self.span(owner..owner + 1)]
    }

    pub fn apply(&self, change: &Splice, forward: bool, current: &[Arc<Paragraph>]) -> Self {
        let (remove, insert) = if forward { (&change.before, &change.after) } else { (&change.after, &change.before) };
        let mut ids = Vec::with_capacity(self.ids.len() - remove.len() + insert.len());
        ids.extend_from_slice(&self.ids[..change.at]);
        ids.extend_from_slice(insert);
        ids.extend_from_slice(&self.ids[change.at + remove.len()..]);
        let mut ranks = vec![usize::MAX; current.len()];
        let mut starts = vec![ids.len(); self.starts.len()];
        let mut next = 0;
        for (i, &id) in ids.iter().enumerate() {
            ranks[id] = i;
            let owner = current[id].owner;
            while next <= owner {
                starts[next] = i;
                next += 1;
            }
        }
        Self { ids, ranks, starts }
    }
}

pub(super) struct Update {
    pub paragraphs: Vec<Arc<Paragraph>>,
    pub splice: Option<Splice>,
    pub selection: Selection,
}

impl Fonts {
    fn restyle(&mut self, style: &Style, change: &Styling) -> Result<Style> {
        let mut out = style.clone();
        match change {
            Styling::Size(size) => out.size = (size.clamp(1., 500.) * 2.).round() * 0.5,
            Styling::Color(color) => out.color = *color,
            Styling::Underline(on) => out.underline = *on,
            Styling::ToggleUnderline => out.underline = !out.underline,
            Styling::Align(_) => {}
            _ => {
                let mut look = style.look();
                match change {
                    Styling::Family(name) => look.family = name.clone(),
                    Styling::Bold(on) => look.bold = *on,
                    Styling::Italic(on) => look.italic = *on,
                    Styling::ToggleBold => look.bold = !look.bold,
                    Styling::ToggleItalic => look.italic = !look.italic,
                    _ => unreachable!(),
                }
                let fonts = system_fonts();
                let face = fonts
                    .find_in_family(&look.family, look.bold, look.italic)
                    .or_else(|| fonts.find_similar(false, false, look.bold, look.italic))
                    .ok_or_else(bad_edit)?;
                out.font = self.file(face_id(face))?;
            }
        }
        Ok(out)
    }
}

impl Book {
    pub(super) fn at(&self, index: usize) -> &Arc<Paragraph> {
        &self.current[self.order.ids[index]]
    }

    pub fn format(&mut self, cursor: &mut Cursor, change: Styling) -> Result<Option<Update>> {
        let selection = cursor.selection;
        if !selection.marked() && !matches!(change, Styling::Align(_)) {
            let from = cursor.style(self).clone();
            cursor.typing = Some(self.fonts.restyle(&from, &change)?);
            return Ok(None);
        }
        let change = match change {
            Styling::ToggleBold => Styling::Bold(!cursor.style(self).look().bold),
            Styling::ToggleItalic => Styling::Italic(!cursor.style(self).look().italic),
            Styling::ToggleUnderline => Styling::Underline(!cursor.style(self).underline),
            c => c,
        };
        let (a, b) = selection.bounds();
        let mut paragraphs = Vec::new();
        for i in a.index..=b.index {
            let p = &self.current[self.order.ids[i]];
            if p.format.frame.is_some() || i == b.index && b.byte == 0 && i > a.index {
                continue;
            }
            let start = if i == a.index { a.byte } else { 0 };
            let end = if i == b.index { b.byte } else { p.text.len() };
            let mut out = (**p).clone();
            if let Styling::Align(align) = change {
                if p.format.align == align {
                    continue;
                }
                out.format.align = align;
            } else {
                if start == end {
                    continue;
                }
                out.text.clear();
                out.runs.clear();
                copy(&mut out, p, 0..start);
                for r in p.runs.iter().filter(|r| r.bytes.start < end && r.bytes.end > start) {
                    let bytes = r.bytes.start.max(start)..r.bytes.end.min(end);
                    let style = self.fonts.restyle(&r.style, &change)?;
                    out.push(&p.text[bytes], r.slot, style, r.link.clone());
                }
                copy(&mut out, p, end..p.text.len());
            }
            out.measure();
            paragraphs.push(Arc::new(out));
        }
        Ok((!paragraphs.is_empty()).then_some(Update { paragraphs, splice: None, selection }))
    }

    pub fn erase(&self, cursor: &Cursor, forward: bool, word: bool) -> Result<Option<Update>> {
        let mut s = cursor.selection;
        if !s.marked() {
            s.head = self.step(s.head, forward, word);
            let start = self.at(s.anchor.index);
            let end = self.at(s.head.index);
            if start.chain != end.chain || !s.marked() {
                return Ok(None);
            }
        }
        self.replace(s, "", cursor.style(self))
    }

    /// CR separates actual paragraphs. LF is Shift+Enter, FF is a page break.
    pub fn replace(&self, selection: Selection, text: &str, style: &Style) -> Result<Option<Update>> {
        if text.is_empty() && !selection.marked() {
            return Ok(None);
        }
        if text
            .chars()
            .any(|c| c < ' ' && !matches!(c, '\t' | '\n' | '\r' | '\x0c') || matches!(c, '\u{fffe}' | '\u{ffff}'))
        {
            return Err(bad_edit());
        }
        let (a, b) = selection.bounds();
        let mut updates = Vec::new();
        let mut ids = Vec::new();
        let mut next_id = self.current.len();
        let mut caret = a;
        // Table cell, section and content-control boundaries survive a large
        // selection. Text can be deleted across them without joining their XML.
        let mut i = a.index;
        while i <= b.index {
            let first = self.at(i);
            if first.format.frame.is_some() {
                ids.push(first.id);
                i += 1;
                continue;
            }
            let mut last = i;
            while last < b.index && self.at(last + 1).chain == first.chain && self.at(last + 1).format.frame.is_none() {
                last += 1;
            }
            let tail = self.at(last);
            let start = if i == a.index { a.byte } else { 0 };
            let end = if last == b.index { b.byte } else { tail.text.len() };
            let insert = if i == a.index { text } else { "" };
            if i == last && start == end && insert.is_empty() {
                ids.push(first.id);
                i += 1;
                continue;
            }
            let like = first
                .at_byte(if selection.marked() { start } else { start.saturating_sub(1) })
                .or_else(|| first.runs.last());
            let slot = like
                .map(|r| r.slot)
                .or_else(|| self.original[first.owner].runs.first().map(|r| r.slot))
                .unwrap_or_else(|| self.original[first.owner].source.as_ref().map_or(0, |r| r.start));
            let link = like.and_then(|r| r.link.clone());
            let mut lines = insert.split('\r').peekable();
            let exit_list = first.format.list.is_some() && first.text.is_empty() && insert == "\r" && a == b;
            if exit_list {
                lines.next();
            }
            let mut head = true;
            while let Some(line) = lines.next() {
                let final_part = lines.peek().is_none();
                let mut p = Paragraph {
                    id: first.id,
                    owner: first.owner,
                    chain: first.chain,
                    next: first.next.clone(),
                    following: first.following,
                    source: first.source.clone(),
                    anchor: None,
                    scope: first.scope,
                    format: first.format.clone(),
                    base: first.base.clone(),
                    label: first.label.clone(),
                    text: String::new(),
                    runs: Vec::new(),
                    images: Vec::new(),
                    width: first.width,
                    rows: Vec::new(),
                };
                if head {
                    copy(&mut p, first, 0..start);
                } else {
                    p.id = next_id;
                    next_id += 1;
                    p.source = None;
                    p.format.page_before = false;
                    p.base = style.clone();
                }
                let new_style = exit_list
                    || !head
                        && !first.following
                        && first.format.list.is_none()
                        && (end == tail.text.len() || last != i);
                let mut typed = style.clone();
                if new_style && let Some(next) = &first.next {
                    p.following = true;
                    p.base = next.base.clone();
                    p.format = next.format.clone();
                    p.label.clear();
                    typed = p.base.clone();
                }
                p.push(line, slot, typed, link.clone());
                let suffix = p.text.len();
                if i == a.index && final_part {
                    caret = Pos { index: i + ids.len(), byte: suffix };
                }
                if final_part {
                    copy(&mut p, tail, end..tail.text.len());
                }
                // Keep media on its side of a split. Anchors to explicit byte
                // positions track replacements, original media retain XML slots.
                if head || final_part {
                    for j in i..=last {
                        let source = self.at(j);
                        for image in &source.images {
                            let at = image.position(source);
                            let belongs_to_tail = j == last && at >= end && (at > start || j != i || start == 0);
                            if !(if belongs_to_tail { final_part } else { head }) {
                                continue;
                            }
                            let mut pic = image.clone();
                            if pic.insert_at.is_some() {
                                pic.insert_at =
                                    Some(if belongs_to_tail { suffix + at.saturating_sub(end) } else { at.min(start) });
                            }
                            p.images.push(pic);
                        }
                    }
                }
                p.measure();
                ids.push(p.id);
                updates.push(Arc::new(p));
                head = false;
            }
            i = last + 1;
        }
        if updates.is_empty() {
            return Ok(None);
        }
        let before = &self.order.ids[a.index..=b.index];
        let splice = (before != ids).then(|| Splice { at: a.index, before: before.to_vec(), after: ids });
        Ok(Some(Update { paragraphs: updates, splice, selection: Selection::collapsed(caret) }))
    }
}

impl super::Image {
    pub(super) fn position(&self, p: &Paragraph) -> usize {
        self.slot.map_or(self.insert_at.unwrap_or(p.text.len()), |slot| {
            let i = p.runs.partition_point(|r| r.slot < slot);
            p.runs.get(i).map_or(p.text.len(), |r| r.bytes.start)
        })
    }
}
