//! Document model, background rendering and content editing of koko-pdf, without user interface.
//!
//! * [`session`] - an open document on its own thread, commands and status;
//! * [`render`] - worker threads that draw pages;
//! * [`readers`] - extra copies of the file for parallel reading;
//! * [`limits`] - sizes of the caches;
//! * [`pages`] - the list of pages and their identity;
//! * [`batch`] - reading many pages on several threads;
//! * [`search`] - finding text in the whole document;
//! * [`content`] - understanding and changing what is on a page.

pub mod batch;
pub mod content;
pub mod limits;
pub mod pages;
pub mod readers;
pub mod render;
pub mod search;
pub mod session;

pub use koko_mupdf as pdf;
