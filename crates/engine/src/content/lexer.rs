//! Splits a content stream into operations.
//!
//! The lexer never copies the stream and reports the exact byte range of every operation. Editing
//! replaces only the ranges that have to change; all other bytes of the page stay as they were.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Number(f64),
    Name(String),
    String(Vec<u8>),
    Array(Vec<Operand>),
    /// Dictionaries, booleans and null: never needed as values.
    Other,
}

impl Operand {
    pub fn number(&self) -> f32 {
        match self {
            Operand::Number(v) => *v as f32,
            _ => 0.0,
        }
    }
}

/// Operators the editor cares about. Everything else is [`Op::Other`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    // graphics state
    Save,
    Restore,
    Concat,
    ExtGState,
    LineWidth,
    // paths
    MoveTo,
    LineTo,
    CurveTo,
    /// `v` and `y`: curves with two explicit control points.
    CurveShort,
    Rect,
    ClosePath,
    Clip,
    /// Painting or ending the current path.
    Paint,
    // text
    BeginText,
    EndText,
    CharSpace,
    WordSpace,
    HorizScale,
    Leading,
    Font,
    RenderMode,
    Rise,
    Move,
    MoveSetLeading,
    TextMatrix,
    NextLine,
    Show,
    ShowArray,
    ShowNextLine,
    ShowNextLineSpaced,
    // colour; the bool is `true` for stroking colours
    ColorSpace(bool),
    Color(bool),
    Gray(bool),
    Rgb(bool),
    Cmyk(bool),
    // objects
    XObject,
    InlineImage,
    Shading,
    BeginMarked,
    EndMarked,
    Other,
}

fn op_from_bytes(b: &[u8]) -> Op {
    match b {
        b"q" => Op::Save,
        b"Q" => Op::Restore,
        b"cm" => Op::Concat,
        b"gs" => Op::ExtGState,
        b"w" => Op::LineWidth,
        b"m" => Op::MoveTo,
        b"l" => Op::LineTo,
        b"c" => Op::CurveTo,
        b"v" | b"y" => Op::CurveShort,
        b"re" => Op::Rect,
        b"h" => Op::ClosePath,
        b"W" | b"W*" => Op::Clip,
        b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => Op::Paint,
        b"BT" => Op::BeginText,
        b"ET" => Op::EndText,
        b"Tc" => Op::CharSpace,
        b"Tw" => Op::WordSpace,
        b"Tz" => Op::HorizScale,
        b"TL" => Op::Leading,
        b"Tf" => Op::Font,
        b"Tr" => Op::RenderMode,
        b"Ts" => Op::Rise,
        b"Td" => Op::Move,
        b"TD" => Op::MoveSetLeading,
        b"Tm" => Op::TextMatrix,
        b"T*" => Op::NextLine,
        b"Tj" => Op::Show,
        b"TJ" => Op::ShowArray,
        b"'" => Op::ShowNextLine,
        b"\"" => Op::ShowNextLineSpaced,
        b"CS" => Op::ColorSpace(true),
        b"cs" => Op::ColorSpace(false),
        b"SC" | b"SCN" => Op::Color(true),
        b"sc" | b"scn" => Op::Color(false),
        b"G" => Op::Gray(true),
        b"g" => Op::Gray(false),
        b"RG" => Op::Rgb(true),
        b"rg" => Op::Rgb(false),
        b"K" => Op::Cmyk(true),
        b"k" => Op::Cmyk(false),
        b"Do" => Op::XObject,
        b"sh" => Op::Shading,
        b"BMC" | b"BDC" => Op::BeginMarked,
        b"EMC" => Op::EndMarked,
        _ => Op::Other,
    }
}

pub fn is_space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delimiter(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

fn is_regular(b: u8) -> bool {
    !is_space(b) && !is_delimiter(b)
}

pub struct Lexer<'a> {
    data: &'a [u8],
    pos: usize,
}

/// Nesting limit for arrays in damaged files.
const MAX_DEPTH: usize = 32;

impl<'a> Lexer<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while let Some(b) = self.peek() {
            if is_space(b) {
                self.pos += 1;
            } else if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    /// Reads the next operation. `operands` is cleared and filled; the range covers the operands and the
    /// operator. Returns `None` at the end of the stream.
    pub fn next_op(&mut self, operands: &mut Vec<Operand>) -> Option<(Op, Range<usize>)> {
        operands.clear();
        let mut start = None;
        loop {
            self.skip_space();
            let at = self.pos;
            let b = self.peek()?;
            start.get_or_insert(at);
            if is_regular(b) && !(b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.')) {
                while self.peek().is_some_and(is_regular) {
                    self.pos += 1;
                }
                let word = &self.data[at..self.pos];
                match word {
                    b"true" | b"false" | b"null" => operands.push(Operand::Other),
                    b"BI" => {
                        self.skip_inline_image();
                        return Some((Op::InlineImage, start.unwrap()..self.pos));
                    }
                    _ => return Some((op_from_bytes(word), start.unwrap()..self.pos)),
                }
            } else if let Some(operand) = self.operand(0) {
                operands.push(operand);
            }
        }
    }

    /// Reads one operand. Always moves forward; stray delimiters are skipped and give `None`.
    fn operand(&mut self, depth: usize) -> Option<Operand> {
        match self.peek()? {
            b'/' => Some(Operand::Name(self.name())),
            b'(' => Some(Operand::String(self.literal_string())),
            b'<' if self.data.get(self.pos + 1) == Some(&b'<') => {
                self.skip_dict();
                Some(Operand::Other)
            }
            b'<' => Some(Operand::String(self.hex_string())),
            b'[' if depth < MAX_DEPTH => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    match self.peek() {
                        None => break,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        Some(_) => items.extend(self.operand(depth + 1)),
                    }
                }
                Some(Operand::Array(items))
            }
            b if b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.') => Some(Operand::Number(self.number())),
            b if is_regular(b) => {
                while self.peek().is_some_and(is_regular) {
                    self.pos += 1;
                }
                Some(Operand::Other)
            }
            _ => {
                self.pos += 1;
                None
            }
        }
    }

    fn number(&mut self) -> f64 {
        let mut negative = false;
        while let Some(b @ (b'+' | b'-')) = self.peek() {
            negative |= b == b'-';
            self.pos += 1;
        }
        let (mut value, mut scale, mut fraction) = (0.0f64, 1.0f64, false);
        while let Some(b) = self.peek() {
            match b {
                b'0'..=b'9' => {
                    value = value * 10.0 + f64::from(b - b'0');
                    if fraction {
                        scale *= 10.0;
                    }
                }
                b'.' if !fraction => fraction = true,
                // "12-34" and "1.2.3": some producers emit them; like in other viewers, the rest is ignored.
                b'-' | b'.' => {
                    while self.peek().is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.')) {
                        self.pos += 1;
                    }
                    break;
                }
                _ => break,
            }
            self.pos += 1;
        }
        let value = value / scale;
        if negative { -value } else { value }
    }

    fn name(&mut self) -> String {
        self.pos += 1;
        let mut bytes = Vec::new();
        while let Some(b) = self.peek().filter(|&b| is_regular(b)) {
            self.pos += 1;
            let hex = |b: Option<&u8>| b.and_then(|&b| (b as char).to_digit(16));
            if b == b'#'
                && let (Some(h), Some(l)) = (hex(self.data.get(self.pos)), hex(self.data.get(self.pos + 1)))
            {
                bytes.push((h * 16 + l) as u8);
                self.pos += 2;
                continue;
            }
            bytes.push(b);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn literal_string(&mut self) -> Vec<u8> {
        self.pos += 1;
        let mut out = Vec::new();
        let mut depth = 1;
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(b);
                }
                b'\\' => {
                    let Some(e) = self.peek() else { break };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                let Some(d @ b'0'..=b'7') = self.peek() else { break };
                                v = v * 8 + u32::from(d - b'0');
                                self.pos += 1;
                            }
                            out.push(v as u8);
                        }
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        other => out.push(other),
                    }
                }
                // An unescaped end of line counts as a single line feed.
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                _ => out.push(b),
            }
        }
        out
    }

    fn hex_string(&mut self) -> Vec<u8> {
        self.pos += 1;
        let mut out = Vec::new();
        let mut high = None;
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'>' {
                break;
            }
            let Some(d) = (b as char).to_digit(16) else { continue };
            match high.take() {
                None => high = Some(d),
                Some(h) => out.push((h * 16 + d) as u8),
            }
        }
        if let Some(h) = high {
            out.push((h * 16) as u8);
        }
        out
    }

    fn skip_dict(&mut self) {
        self.pos += 2;
        let mut depth = 1;
        while depth > 0 {
            self.skip_space();
            let Some(b) = self.peek() else { break };
            let next = self.data.get(self.pos + 1).copied();
            match (b, next) {
                (b'<', Some(b'<')) => {
                    depth += 1;
                    self.pos += 2;
                }
                (b'>', Some(b'>')) => {
                    depth -= 1;
                    self.pos += 2;
                }
                (b'(', _) => drop(self.literal_string()),
                (b'<', _) => drop(self.hex_string()),
                _ => self.pos += 1,
            }
        }
    }

    /// Skips `BI … ID data EI`; the position is right after `BI`.
    fn skip_inline_image(&mut self) {
        let (mut width, mut height, mut bits, mut components) = (0usize, 0usize, 8usize, Some(1usize));
        let mut has_filter = false;
        loop {
            self.skip_space();
            match self.peek() {
                None => return,
                Some(b'/') => {
                    let key = self.name();
                    self.skip_space();
                    let at = self.pos;
                    let value = self.operand(0);
                    let number = || value.as_ref().map_or(0.0, Operand::number).max(0.0) as usize;
                    match key.as_str() {
                        "W" | "Width" => width = number(),
                        "H" | "Height" => height = number(),
                        "BPC" | "BitsPerComponent" => bits = number(),
                        "IM" | "ImageMask" if self.data[at..self.pos].starts_with(b"true") => bits = 1,
                        "F" | "Filter" => has_filter = !matches!(&value, Some(Operand::Array(a)) if a.is_empty()),
                        "CS" | "ColorSpace" => {
                            components = match &value {
                                Some(Operand::Name(n)) => match n.as_str() {
                                    "G" | "DeviceGray" | "CalGray" => Some(1),
                                    "RGB" | "DeviceRGB" | "CalRGB" => Some(3),
                                    "CMYK" | "DeviceCMYK" => Some(4),
                                    _ => None,
                                },
                                // Indexed: one component per pixel.
                                Some(Operand::Array(a)) => {
                                    matches!(a.first(), Some(Operand::Name(n)) if n == "I" || n == "Indexed")
                                        .then_some(1)
                                }
                                _ => None,
                            }
                        }
                        _ => {}
                    }
                }
                Some(b'I') if self.data[self.pos..].starts_with(b"ID") => {
                    self.pos += 2;
                    break;
                }
                Some(_) => self.pos += 1,
            }
        }
        // One white space character separates ID from the data.
        if self.peek().is_some_and(is_space) {
            self.pos += 1;
        }
        // The length of uncompressed data is known; compressed data has to be searched for its end.
        if !has_filter && let Some(n) = components {
            let stride = (width * n * bits).div_ceil(8);
            self.pos = (self.pos + stride * height).min(self.data.len());
        }
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos..].starts_with(b"EI") && self.is_inline_image_end() {
                self.pos += 2;
                return;
            }
            self.pos += 1;
        }
        self.pos = self.data.len();
    }

    /// `EI` inside binary data is told apart by what follows: operators are plain ASCII.
    fn is_inline_image_end(&self) -> bool {
        let before = self.pos == 0 || is_space(self.data[self.pos - 1]) || self.data[self.pos - 1] == b'>';
        let after = &self.data[self.pos + 2..];
        before
            && after.first().is_none_or(|&b| is_space(b))
            && after.iter().take(16).all(|&b| is_space(b) && b != 0 || (32..127).contains(&b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(data: &[u8]) -> Vec<(Op, Vec<Operand>, String)> {
        let mut lexer = Lexer::new(data);
        let mut operands = Vec::new();
        let mut result = Vec::new();
        while let Some((op, range)) = lexer.next_op(&mut operands) {
            result.push((op, operands.clone(), String::from_utf8_lossy(&data[range]).into_owned()));
        }
        result
    }

    #[test]
    fn operations_carry_exact_ranges() {
        let r = ops(b"q 1 0 0 -1.5 .5 +3 cm % comment\n/F1 12 Tf(Hi\\051)Tj Q");
        assert_eq!(r.iter().map(|o| o.0).collect::<Vec<_>>(), [Op::Save, Op::Concat, Op::Font, Op::Show, Op::Restore]);
        assert_eq!(r[1].1.iter().map(Operand::number).collect::<Vec<_>>(), [1.0, 0.0, 0.0, -1.5, 0.5, 3.0]);
        assert_eq!(r[1].2, "1 0 0 -1.5 .5 +3 cm");
        assert_eq!(r[2].1[0], Operand::Name("F1".into()));
        assert_eq!(r[3].1[0], Operand::String(b"Hi)".to_vec()));
        assert_eq!(r[3].2, "(Hi\\051)Tj");
    }

    #[test]
    fn unusual_numbers_are_accepted() {
        let r = ops(b"72 700Td 12-34 1.5.7 --5 rg");
        assert_eq!((r[0].0, r[0].1[1].number()), (Op::Move, 700.0));
        assert_eq!(r[1].1.iter().map(Operand::number).collect::<Vec<_>>(), [12.0, 1.5, -5.0]);
    }

    #[test]
    fn strings_and_arrays_are_decoded() {
        let r = ops(b"[(a(b)c\\\r\nd) -120.5 <48 65 6>] TJ /A#42 <</MCID 0/X(>>)>> BDC");
        let Operand::Array(items) = &r[0].1[0] else { panic!() };
        assert_eq!(items[0], Operand::String(b"a(b)cd".to_vec()));
        assert_eq!(items[1], Operand::Number(-120.5));
        assert_eq!(items[2], Operand::String(vec![0x48, 0x65, 0x60]));
        assert_eq!(r[1].0, Op::BeginMarked);
        assert_eq!(r[1].1, [Operand::Name("AB".into()), Operand::Other]);
    }

    #[test]
    fn inline_images_are_skipped() {
        // Raw data containing " EI " must not end the image early when its length is known.
        let r = ops(b"BI /W 4 /H 2 /BPC 8 /CS /G ID \x00 EI x\x01\x02 EI q");
        assert_eq!(r.iter().map(|o| o.0).collect::<Vec<_>>(), [Op::InlineImage, Op::Save]);
        let r = ops(b"BI /W 9/H 9/F/Fl ID \x00EI\xff EI \x80\x81\x82 EI\nQ");
        assert_eq!(r.iter().map(|o| o.0).collect::<Vec<_>>(), [Op::InlineImage, Op::Restore]);
    }

    #[test]
    fn damaged_input_ends_cleanly() {
        for data in [&b"(abc"[..], b"[1 2 (x", b"<</A", b"BI /W 5", b"<41", b")>]}{", b"/", b"1 2 3"] {
            ops(data);
        }
    }
}
