//! Document model, background rendering and content editing of kokodoc, without user interface.
//!
//! * [`session`] - an open document as the interface sees it: commands and status;
//! * `actor`, [`edits`], `save`, `rescue` - the document thread: history, page operations, writing files,
//!   damaged files;
//! * [`vsdx`] - native Visio scenes, editing, reading and writing the document package;
//! * [`docx`] - WordprocessingML, pagination and native editing;
//! * `drafts` - changing what is on a page while the user watches;
//! * [`objects`] - what can be edited on a page, for the interface;
//! * [`images`] - picture files as contents of a document;
//! * [`attachments`] - files attached to a document;
//! * [`forms`], `fieldlook` - fields that the reader fills in, and how their contents are drawn;
//! * [`render`] - worker threads that draw pages;
//! * [`readers`] - extra copies of the file for parallel reading;
//! * [`print`], [`printer`] - printing in the background;
//! * [`limits`] - sizes of the caches;
//! * [`pages`] - the list of pages and their identity;
//! * [`batch`] - reading many pages on several threads;
//! * [`search`] - finding text in the whole document;
//! * [`safety`] - going on after a mistake in the program itself;
//! * [`content`] - understanding and changing what is on a page.

mod actor;
pub mod attachments;
pub mod batch;
pub mod content;
pub mod docx;
mod drafts;
pub mod edits;
mod fieldlook;
pub mod forms;
pub mod images;
pub mod limits;
pub mod objects;
mod opc;
pub mod pages;
pub mod print;
pub mod printer;
pub mod readers;
pub mod render;
mod rescue;
pub mod safety;
mod save;
pub mod search;
pub mod session;
pub mod vsdx;

pub use kokodoc_mupdf as pdf;
