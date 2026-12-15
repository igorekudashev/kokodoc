//! User interface of koko-pdf. The program itself is in `main.rs`; keeping everything here lets tests run
//! the complete interface without a window.

pub mod app;
pub mod commands;
pub mod crash;
pub mod edit;
mod fields;
pub mod files;
pub mod layout;
pub mod messages;
pub mod pagemenu;
mod printing;
pub mod questions;
pub mod scroll;
pub mod selection;
pub mod settings;
pub mod sidebar;
pub mod tab;
pub mod theme;
pub mod tiles;
pub mod typing;
pub mod view;

pub use app::App;
