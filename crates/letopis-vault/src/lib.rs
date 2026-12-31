//! One-way Obsidian vault export: Markdown per item and project, with frontmatter and
//! topic tags — and the standing pages under `Pages/`.
//!
//! [`render`] and [`pages`] are pure: items and pages in, (path, Markdown) notes out.
//! [`DirVaultWriter`] is the only I/O: it puts those notes on disk under the vault root.

pub mod pages;
pub mod render;
pub mod writer;

pub use writer::DirVaultWriter;
