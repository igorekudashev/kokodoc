//! Everything the user can ask for, whether with a button, a key or a menu.

use koko_engine::attachments::FileChoice;
use koko_engine::pages::PageId;

/// Page commands concern the pages chosen in the side panel, or the page on screen if none are chosen.
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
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
}
