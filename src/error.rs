use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Unsupported file type. Only CBR, CBZ, PDF, and EPUB files are supported.")]
    UnsupportedFile(PathBuf),
    #[error("Support for {0} files was not compiled in")]
    FormatDisabled(&'static str),
    #[error("Quality must be between 1 and 100")]
    InvalidQuality(u8),
    #[error("Target height and maximum dimension must be at least 1")]
    InvalidDimension,
    #[error("Cancelled")]
    Cancelled,
    #[error("No images found in {}", .0.display())]
    NoImages(PathBuf),
    #[error("Refusing to overwrite existing file {}", .0.display())]
    OutputExists(PathBuf),
    #[error(
        "{0} page(s) could not be extracted; refusing to replace the original without a backup"
    )]
    PagesDropped(usize),
    #[error("Extraction failed: {0}")]
    Extract(String),
    #[error("Image processing failed: {0}")]
    Image(String),
    #[error("Invalid glob pattern: {0}")]
    Pattern(#[from] glob::PatternError),
    #[error("ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("Image error: {0}")]
    Decode(#[from] image::ImageError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
