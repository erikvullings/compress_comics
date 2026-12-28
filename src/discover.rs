use crate::error::{Error, Result};
use glob::glob;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComicType {
    Cbz,
    Cbr,
    Pdf,
    Epub,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComicFile {
    pub path: PathBuf,
    pub file_type: ComicType,
}

/// Classify a file by its extension.
pub fn detect_comic_file(path: &Path) -> Result<ComicFile> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_lowercase);

    let file_type = match extension.as_deref() {
        Some("cbz") => ComicType::Cbz,
        Some("cbr") => ComicType::Cbr,
        Some("pdf") if cfg!(feature = "pdf") => ComicType::Pdf,
        Some("pdf") => return Err(Error::FormatDisabled("PDF")),
        Some("epub") if cfg!(feature = "epub") => ComicType::Epub,
        Some("epub") => return Err(Error::FormatDisabled("EPUB")),
        _ => return Err(Error::UnsupportedFile(path.to_path_buf())),
    };

    Ok(ComicFile {
        path: path.to_path_buf(),
        file_type,
    })
}

/// All comic files below `dir`, in name order.
pub fn find_comic_files(dir: &Path) -> Vec<ComicFile> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| detect_comic_file(e.path()).ok())
        .collect()
}

/// Comic files matching `pattern`. A relative pattern with no match is retried
/// recursively (`**/<pattern>`).
pub fn glob_comic_files(pattern: &str) -> Result<Vec<ComicFile>> {
    let mut patterns = vec![pattern.to_string()];
    if !Path::new(pattern).is_absolute() && !pattern.starts_with('/') && !pattern.starts_with("**")
    {
        patterns.push(format!("**/{pattern}"));
    }

    for attempt in patterns {
        let files: Vec<ComicFile> = glob(&attempt)?
            .filter_map(|entry| entry.ok())
            .filter(|path| path.is_file())
            .filter_map(|path| detect_comic_file(&path).ok())
            .collect();
        if !files.is_empty() {
            return Ok(files);
        }
    }

    Ok(Vec::new())
}
