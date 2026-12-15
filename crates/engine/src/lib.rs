//! Document model, background rendering and content editing of koko-pdf, without user interface.
//!
//! * [`session`] - an open document as the interface sees it: commands and status;
//! * `actor`, [`edits`], `save` - the document thread: history, page operations, writing files;
//! * `images` - pictures as page contents;
//! * [`render`] - worker threads that draw pages;
//! * [`readers`] - extra copies of the file for parallel reading;
//! * [`limits`] - sizes of the caches;
//! * [`pages`] - the list of pages and their identity;
//! * [`batch`] - reading many pages on several threads;
//! * [`search`] - finding text in the whole document;
//! * [`content`] - understanding and changing what is on a page.

mod actor;
pub mod batch;
pub mod content;
pub mod edits;
mod images;
pub mod limits;
pub mod pages;
pub mod readers;
pub mod render;
mod save;
pub mod search;
pub mod session;

pub use koko_mupdf as pdf;
