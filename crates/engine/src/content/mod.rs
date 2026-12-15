//! Understanding and changing the contents of a page.
//!
//! * [`lexer`] splits a content stream into operations with exact byte ranges;
//! * [`interp`] runs the operations and produces a [`model::PageModel`]: where every glyph and image is
//!   and which bytes put it there;
//! * [`lines`] groups glyphs into lines as a reader sees them;
//! * [`layout`] places the characters of an edited line;
//! * [`fonts`] finds glyphs for typed characters and embeds installed fonts;
//! * [`edit`] rewrites the affected operations and leaves the rest of the page untouched.

pub mod edit;
pub mod fonts;
pub mod interp;
pub mod layout;
pub mod lexer;
pub mod lines;
pub mod model;

pub use edit::{Editor, TextChange};
pub use fonts::{FaceId, FontBook};
pub use interp::read_page;
pub use layout::{Align, CharStyle, LineChange, NewChar, diff_line, replace_line};
pub use lines::{Line, LineChar, LineGlyph, find_lines};
pub use model::*;
