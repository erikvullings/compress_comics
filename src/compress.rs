use crate::discover::detect_comic_file;
use crate::error::{Error, Result};
use crate::options::{CopyNaming, Options, OutputMode};
use crate::{extract, images};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempPath;
use walkdir::WalkDir;
use zip::{write::FileOptions, ZipWriter};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Overall completion of this file, 0-100.
    Percent(u8),
    /// A recoverable problem, such as an image that was kept as is.
    Warning(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// At least one image was re-encoded.
    Compressed,
    /// Only the container changed.
    Converted,
    /// Savings were below the threshold; nothing was written.
    SkippedBelowThreshold,
    DryRun,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub outcome: Outcome,
    pub original_size: u64,
    /// 0 for a dry run; `original_size` when skipped.
    pub output_size: u64,
    pub images_processed: usize,
    pub images_skipped: usize,
    /// Pages of a PDF or EPUB that could not be extracted.
    pub pages_dropped: usize,
    /// The file written, or that a dry run would write.
    pub output_path: Option<PathBuf>,
}

pub(crate) struct Context<'a> {
    pub progress: &'a (dyn Fn(Progress) + Sync),
    pub cancel: &'a AtomicBool,
}

impl Context<'_> {
    pub fn check_cancelled(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub fn percent(&self, value: u8) {
        (self.progress)(Progress::Percent(value));
    }

    pub fn warn(&self, message: String) {
        (self.progress)(Progress::Warning(message));
    }
}

/// Compress one comic book file.
///
/// `progress` is called from worker threads. Setting `cancel` makes the call
/// return [`Error::Cancelled`] without touching the input or writing output.
pub fn compress(
    path: impl AsRef<Path>,
    options: &Options,
    progress: impl Fn(Progress) + Sync,
    cancel: &AtomicBool,
) -> Result<Report> {
    let path = path.as_ref();
    let ctx = Context {
        progress: &progress,
        cancel,
    };

    if !(1..=100).contains(&options.quality) {
        return Err(Error::InvalidQuality(options.quality));
    }
    if options.target_height == 0 || options.max_dimension == 0 {
        return Err(Error::InvalidDimension);
    }
    ctx.check_cancelled()?;

    let comic = detect_comic_file(path)?;
    let original_size = fs::metadata(path)?.len();
    let target = target_path(path, options)?;
    check_replace_targets(path, &target, &options.output)?;

    let temp_dir = tempfile::tempdir()?;
    ctx.percent(10);

    let pages_dropped = extract::extract(&comic, temp_dir.path(), &ctx)?;
    if pages_dropped > 0 {
        ctx.warn(format!("{pages_dropped} page(s) could not be extracted"));
    }
    ctx.percent(30);

    if !images::has_pages(temp_dir.path()) {
        return Err(Error::NoImages(path.to_path_buf()));
    }

    let (processed, skipped) = images::process_images(temp_dir.path(), options, &ctx)?;
    ctx.percent(80);

    let mut report = Report {
        outcome: if processed > 0 && !options.skip_compression {
            Outcome::Compressed
        } else {
            Outcome::Converted
        },
        original_size,
        output_size: 0,
        images_processed: processed,
        images_skipped: skipped,
        pages_dropped,
        output_path: Some(target.clone()),
    };

    if options.dry_run {
        report.outcome = Outcome::DryRun;
        ctx.percent(100);
        return Ok(report);
    }

    if pages_dropped > 0 && options.output == (OutputMode::Overwrite { backup: false }) {
        return Err(Error::PagesDropped(pages_dropped));
    }

    // Written under a temporary name in the target directory, so that neither
    // the input nor an earlier output is damaged by a failure or cancellation.
    let archive = create_archive(temp_dir.path(), path, &target, &ctx)?;
    ctx.percent(90);
    report.output_size = fs::metadata(&archive)?.len();

    let savings_percent = if original_size > 0 {
        (original_size as f64 - report.output_size as f64) / original_size as f64 * 100.0
    } else {
        0.0
    };

    if !options.skip_compression && processed == 0 && savings_percent < options.min_savings {
        report.outcome = Outcome::SkippedBelowThreshold;
        report.output_size = original_size;
        report.output_path = None;
    } else {
        ctx.check_cancelled()?;
        finalize(archive, path, &target, &options.output)?;
    }

    ctx.percent(100);
    Ok(report)
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn target_path(input: &Path, options: &Options) -> Result<PathBuf> {
    let stem = input
        .file_stem()
        .ok_or_else(|| Error::UnsupportedFile(input.to_path_buf()))?
        .to_string_lossy();

    Ok(match &options.output {
        OutputMode::Copy { dir, naming } => {
            let name = match naming {
                CopyNaming::Optimized => format!(
                    "{stem} optimized_{}_q{}.cbr",
                    options.format.extension(),
                    options.quality
                ),
                CopyNaming::Compressed => format!("{stem} compressed_q{}.cbr", options.quality),
            };
            dir.as_deref().unwrap_or(parent_dir(input)).join(name)
        }
        // `book.CBR` and `book.cbr` are one file on macOS and Windows.
        OutputMode::Overwrite { .. } if has_cbr_extension(input) => input.to_path_buf(),
        OutputMode::Overwrite { .. } => parent_dir(input).join(format!("{stem}.cbr")),
    })
}

fn has_cbr_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cbr"))
}

fn backup_path(input: &Path) -> PathBuf {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    let extension = input
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("cbr");
    parent_dir(input).join(format!("{stem}_original.{extension}"))
}

/// Overwriting must never destroy a file other than the input.
fn check_replace_targets(input: &Path, target: &Path, mode: &OutputMode) -> Result<()> {
    let OutputMode::Overwrite { backup } = mode else {
        return Ok(());
    };
    if target != input && target.exists() {
        return Err(Error::OutputExists(target.to_path_buf()));
    }
    let backup_path = backup_path(input);
    if *backup && backup_path.exists() {
        return Err(Error::OutputExists(backup_path));
    }
    Ok(())
}

fn create_archive(source: &Path, input: &Path, target: &Path, ctx: &Context) -> Result<TempPath> {
    let temp = tempfile::Builder::new()
        .prefix(".compress_comics-")
        .suffix(".tmp")
        .tempfile_in(parent_dir(target))?;

    let mut zip = ZipWriter::new(temp.as_file());
    let options = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Deflated);

    for entry in WalkDir::new(source)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        ctx.check_cancelled()?;
        let Ok(relative) = entry.path().strip_prefix(source) else {
            continue;
        };
        // ZIP entry names use `/` on every platform.
        let name = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        zip.start_file(name, options)?;
        std::io::copy(&mut File::open(entry.path())?, &mut zip)?;
    }
    zip.finish()?;
    // The original may be removed next, so the archive must be on disk.
    temp.as_file().sync_all()?;

    // Temporary files are private by default; give the result the input's mode.
    #[cfg(unix)]
    fs::set_permissions(temp.path(), fs::metadata(input)?.permissions())?;
    #[cfg(not(unix))]
    let _ = input;

    Ok(temp.into_temp_path())
}

fn finalize(archive: TempPath, input: &Path, target: &Path, mode: &OutputMode) -> Result<()> {
    match mode {
        OutputMode::Copy { .. } => archive.persist(target).map_err(|e| e.error.into()),
        OutputMode::Overwrite { backup: true } => {
            let backup = backup_path(input);
            check_replace_targets(input, target, mode)?;
            fs::rename(input, &backup)?;
            archive.persist_noclobber(target).map_err(|e| {
                // Put the original back under its own name.
                let _ = fs::rename(&backup, input);
                e.error.into()
            })
        }
        OutputMode::Overwrite { backup: false } if target == input => {
            archive.persist(target).map_err(|e| e.error.into())
        }
        OutputMode::Overwrite { backup: false } => {
            archive.persist_noclobber(target).map_err(|e| e.error)?;
            fs::remove_file(input)?;
            Ok(())
        }
    }
}
