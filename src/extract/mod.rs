//! Unpack a comic's pages into a directory.

#[cfg(feature = "epub")]
mod epub;
#[cfg(feature = "pdf")]
mod pdf;

use crate::compress::Context;
use crate::discover::{ComicFile, ComicType};
use crate::error::{Error, Result};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

/// Returns the number of pages that could not be extracted.
pub(crate) fn extract(comic: &ComicFile, dir: &Path, ctx: &Context) -> Result<usize> {
    match comic.file_type {
        ComicType::Cbz => extract_zip(&comic.path, dir, ctx),
        // Some CBR files are actually ZIP.
        ComicType::Cbr => match extract_rar(&comic.path, dir, ctx) {
            Err(rar) if !matches!(rar, Error::Cancelled) => extract_zip(&comic.path, dir, ctx)
                .map_err(|zip| match zip {
                    Error::Cancelled => zip,
                    _ => Error::Extract(format!(
                        "Failed to extract CBR file as both RAR ({rar}) and ZIP ({zip})"
                    )),
                }),
            result => result,
        },
        #[cfg(feature = "pdf")]
        ComicType::Pdf => pdf::extract_pdf_archive(&comic.path, dir, ctx),
        #[cfg(not(feature = "pdf"))]
        ComicType::Pdf => Err(Error::FormatDisabled("PDF")),
        #[cfg(feature = "epub")]
        ComicType::Epub => epub::extract_epub_archive(&comic.path, dir, ctx),
        #[cfg(not(feature = "epub"))]
        ComicType::Epub => Err(Error::FormatDisabled("EPUB")),
    }
}

/// Returns the number of entries rejected as unsafe.
fn extract_zip(archive_path: &Path, dir: &Path, ctx: &Context) -> Result<usize> {
    let file = File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))?;

    let mut rejected = 0;

    for i in 0..archive.len() {
        ctx.check_cancelled()?;
        let mut entry = archive.by_index(i)?;
        // enclosed_name rejects path traversal (zip slip)
        let Some(relative) = entry.enclosed_name() else {
            rejected += 1;
            continue;
        };
        let path = dir.join(relative);

        if entry.is_dir() {
            fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut File::create(&path)?)?;
    }

    Ok(rejected)
}

/// Returns the number of entries rejected as unsafe.
fn extract_rar(archive_path: &Path, dir: &Path, ctx: &Context) -> Result<usize> {
    let fail = |e: rars::Error| Error::Extract(e.to_string());
    let archive = rars::ArchiveReader::read_path(archive_path).map_err(fail)?;
    let mut rejected = 0;
    let mut failure = None;

    archive
        .extract_with_control(rars::ArchiveReadOptions::default(), |member| {
            if ctx.check_cancelled().is_err() {
                return Ok(rars::ExtractionDecision::Stop);
            }
            let Some(relative) = safe_path(&member.meta.name_lossy()) else {
                rejected += 1;
                // A solid archive must still decode what it does not keep.
                return Ok(rars::ExtractionDecision::Extract(Box::new(std::io::sink())));
            };
            let path = dir.join(relative);
            let created = if member.meta.is_directory {
                fs::create_dir_all(&path).map(|()| None)
            } else {
                fs::create_dir_all(path.parent().unwrap_or(dir))
                    .and_then(|()| File::create(&path))
                    .map(Some)
            };
            Ok(match created {
                Ok(Some(file)) => rars::ExtractionDecision::Extract(Box::new(file)),
                Ok(None) => rars::ExtractionDecision::Skip,
                Err(e) => {
                    failure = Some(e);
                    rars::ExtractionDecision::Stop
                }
            })
        })
        .map_err(fail)?;

    ctx.check_cancelled()?;
    match failure {
        Some(e) => Err(e.into()),
        None => Ok(rejected),
    }
}

/// A relative path that cannot leave the extraction directory, on any platform.
fn safe_path(name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') {
        return None;
    }
    let mut path = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            // `:` is a Windows drive or alternate data stream.
            ".." => return None,
            part if part.contains([':', '\0']) => return None,
            part => path.push(part),
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}
