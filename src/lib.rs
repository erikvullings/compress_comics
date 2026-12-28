//! Compress comic books (CBR/CBZ/PDF/EPUB) into ZIP-based `.cbr` archives.
//!
//! ```no_run
//! use compress_comics::{compress, Options};
//! use std::sync::atomic::AtomicBool;
//!
//! let cancel = AtomicBool::new(false);
//! let report = compress("book.cbz", &Options::default(), |_| {}, &cancel)?;
//! println!("{} -> {} bytes", report.original_size, report.output_size);
//! # Ok::<(), compress_comics::Error>(())
//! ```
//!
//! Work is spread over the global rayon thread pool.

mod compress;
mod discover;
mod error;
mod extract;
mod images;
mod options;

pub use compress::{compress, Outcome, Progress, Report};
pub use discover::{detect_comic_file, find_comic_files, glob_comic_files, ComicFile, ComicType};
pub use error::{Error, Result};
pub use options::{CopyNaming, ImageResizeMode, Landscape, Options, OutputFormat, OutputMode};
