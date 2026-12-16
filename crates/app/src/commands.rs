//! Everything the user can ask for, whether with a button, a key or a menu.

use kokodoc_engine::attachments::FileChoice;
use kokodoc_engine::pages::PageId;
use kokodoc_engine::pdf::Point;
use kokodoc_engine::session::PageLink;

/// Page commands concern the pages chosen in the side panel, or the page on screen if none are chosen.
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
    NewTab,
    Open,
    /// Make a new document out of several files.
    Join,
    Save,
    SaveAs,
    Print,
    Undo,
    Redo,
    Find,
    CloseTab,
    SelectAllPages,
    DeletePages,
    /// Quarters of a turn, clockwise.
    RotatePages(i32),
    /// New pages come behind the chosen ones.
    InsertBlank,
    InsertFiles,
    ExtractPages,
    /// Puts the chosen pages in front of another one or at the end.
    MovePages(Option<PageId>),
    /// Turns the editing mode on or off.
    Edit,
    AddPicture,
    ReplacePicture,
    /// Attach files to the document.
    AttachFiles,
    /// Write an attached file to disk; its name is proposed.
    SaveFile(FileChoice, String),
    /// Remove an attached file, named by its key.
    DetachFile(Vec<u8>),

    // The menu on a page.
    /// The marked text, or the marked part of the text that is being typed.
    Copy,
    Cut,
    SelectAll,
    /// Takes the contents of the clipboard, for a place on a page if it is given.
    Paste(Option<(PageId, Point)>),
    CopyText(String),
    Follow(PageLink),
    /// Places are in points from the upper left corner of the page.
    EditTextAt(PageId, Point),
    AddTextAt(PageId, Point),
    AddPictureAt(PageId, Point),
    DeletePicture,
    /// A page command for this page, whatever is chosen in the side panel.
    OnPage(PageId, Box<UiCommand>),
}
