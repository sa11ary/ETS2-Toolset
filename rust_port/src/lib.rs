//! Rust port of ETS2/ATS Toolset.
//!
//! The Python EXEs remain the shipped, proven builds.  This crate is the
//! side-by-side Rust implementation: every module is covered by unit tests and
//! by JSON fixtures generated from the Python source, so a module can replace
//! its Python counterpart only after exact parity is proven.

pub mod app;
pub mod ctk;
pub mod dlc_manager;
pub mod game_features;
pub mod mod_manager;
pub mod mod_order;
pub mod nav_icons;
pub mod native_dialogs;
pub mod order_history;
pub mod order_import;
pub mod paths;
pub mod png_loader;
pub mod plugin_manager;
pub mod preferences;
pub mod save_manager;
pub mod save_tools;
pub mod scs_archive;
pub mod sii;
pub mod sii_binary;
pub mod theme;
pub mod truck_catalog;
pub mod truck_purchase;
pub mod version_check;

pub use game_features::{Feature, FEATURES};
