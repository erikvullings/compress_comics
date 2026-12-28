use anyhow::{Context, Result};
use clap::Parser;
use compress_comics::{
    compress, detect_comic_file, find_comic_files, glob_comic_files, ComicFile, CopyNaming,
    ImageResizeMode, Landscape, Options, Outcome, OutputFormat, OutputMode, Progress, Report,
};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

#[derive(Parser)]
#[command(author, version, about = "Compress comic book files (CBR/CBZ/PDF/EPUB) with parallel processing", long_about = None)]
struct Args {
    /// Input file or directory to process. If directory, processes all comic files
    #[arg(value_name = "INPUT")]
    input: Option<PathBuf>,

    /// Output format: webp, png, or jpeg
    #[arg(long, default_value = "webp")]
    format: OutputFormat,

    /// Image quality for lossy formats (1-100)
    #[arg(short, long, default_value = "90")]
    quality: u8,

    /// Target height for images
    #[arg(short = 'H', long, default_value = "1800")]
    target_height: u32,

    /// Maximum dimension for fallback
    #[arg(short, long, default_value = "1200")]
    max_dimension: u32,

    /// Rename original file to <name>_original.<ext> and give compressed file the original name
    #[arg(short, long)]
    rename_original: bool,

    /// Glob pattern for file selection (e.g., "ABC*.cbr")
    #[arg(short, long)]
    glob_pattern: Option<String>,

    /// Minimum compression savings required to keep compressed file
    #[arg(long, default_value = "5.0")]
    min_savings: f64,

    /// Enable verbose output with detailed warnings
    #[arg(short, long)]
    verbose: bool,

    /// Skip image compression - keep original images, just convert format
    #[arg(short = 'S', long)]
    skip_compression: bool,

    /// Split landscape/two-page images into two separate portrait pages
    #[arg(long)]
    split_landscape: bool,

    /// Output directory for compressed files (default: same as input)
    #[arg(short, long)]
    output_dir: Option<PathBuf>,

    /// Resize mode: height, width, largest, smallest
    #[arg(long, default_value = "height")]
    resize_mode: ImageResizeMode,

    /// Number of parallel threads (default: number of CPU cores)
    #[arg(short, long)]
    threads: Option<usize>,

    /// Preview what would be processed without writing any files
    #[arg(long)]
    dry_run: bool,

    /// Rotate landscape images 90 degrees instead of splitting (cannot use with --split-landscape)
    #[arg(long, conflicts_with = "split_landscape")]
    rotate_landscape: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();

    if !(1..=100).contains(&args.quality) {
        anyhow::bail!("Quality must be between 1 and 100");
    }

    // Configure rayon thread pool
    if let Some(n) = args.threads {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build_global()
            .expect("Failed to set global thread pool");
    }

    let input_path = args.input.clone().unwrap_or_else(|| PathBuf::from("."));

    if !input_path.exists() {
        anyhow::bail!("Input path does not exist: {}", input_path.display());
    }

    let comic_files = if let Some(pattern) = &args.glob_pattern {
        find_by_glob(pattern)?
    } else if input_path.is_file() {
        vec![detect_comic_file(&input_path)?]
    } else {
        find_comic_files(&input_path)
    };

    if comic_files.is_empty() {
        if args.glob_pattern.is_some() {
            // Error message already printed in find_comic_files_by_glob
        } else {
            println!("No comic files found in the specified path.");
        }
        return Ok(());
    }

    if args.verbose {
        println!("📁 Found files:");
        for file in &comic_files {
            println!("   - {}", file.path.display());
        }
        println!();
    }

    println!("🚀 Found {} comic file(s) to process", comic_files.len());
    if args.skip_compression {
        println!("Mode: Format conversion (no image compression)");
    } else {
        println!(
            "Settings: Quality={}, Target Height={}px, Format={}, Resize={:?}",
            args.quality,
            args.target_height,
            format!("{:?}", args.format).to_lowercase(),
            args.resize_mode
        );
    }
    if args.split_landscape {
        println!("Extra: Splitting landscape images into two pages");
    }
    if args.rotate_landscape {
        println!("Extra: Rotating landscape images 90°");
    }
    if args.dry_run {
        println!("Mode: DRY RUN — no files will be written");
    }
    println!("-----------------------------------------------------");

    let options = options(&args);
    let cancel = AtomicBool::new(false);
    let multi_progress = MultiProgress::new();
    let overall_progress = multi_progress.add(ProgressBar::new(comic_files.len() as u64));
    overall_progress.set_style(
        ProgressStyle::default_bar()
            .template(
                "{spinner:.green} {pos}/{len} files [{elapsed} < {eta}] [{bar:40.cyan/blue}]",
            )?
            .progress_chars("█▉▊▋▌▍▎▏ "),
    );

    let stats = Mutex::new(HashMap::new());

    comic_files.par_iter().for_each(|comic_file| {
        let file_progress = multi_progress.add(ProgressBar::new(100));
        let style_result = ProgressStyle::default_bar()
            .template("  {msg} [{elapsed_precise}] [{bar:30.green/yellow}] {percent}%")
            .unwrap()
            .progress_chars("█▉▊▋▌▍▎▏ ");
        file_progress.set_style(style_result);
        file_progress.set_message(format!(
            "{}",
            comic_file.path.file_name().unwrap().to_string_lossy()
        ));

        let report = compress(
            &comic_file.path,
            &options,
            |event| match event {
                Progress::Percent(percent) => file_progress.set_position(percent.into()),
                Progress::Warning(message) => {
                    if args.verbose {
                        file_progress.suspend(|| eprintln!("Warning: {message}"));
                    }
                }
            },
            &cancel,
        );

        match &report {
            Ok(report) => file_progress.finish_with_message(finish_message(report)),
            Err(e) => file_progress.finish_with_message(format!("❌ Failed: {e}")),
        }
        stats
            .lock()
            .unwrap()
            .insert(comic_file.path.clone(), report.map_err(|e| e.to_string()));
        overall_progress.inc(1);
    });

    overall_progress.finish_with_message("🎉 All files processed!");

    print_summary(&stats.lock().unwrap(), args.dry_run);

    Ok(())
}

/// Map the command line onto library options.
fn options(args: &Args) -> Options {
    Options {
        quality: args.quality,
        target_height: args.target_height,
        max_dimension: args.max_dimension,
        resize_mode: args.resize_mode,
        format: args.format,
        landscape: if args.split_landscape {
            Landscape::Split
        } else if args.rotate_landscape {
            Landscape::Rotate
        } else {
            Landscape::Keep
        },
        skip_compression: args.skip_compression,
        min_savings: args.min_savings,
        dry_run: args.dry_run,
        output: if args.rename_original {
            OutputMode::Overwrite { backup: true }
        } else {
            OutputMode::Copy {
                dir: args.output_dir.clone(),
                naming: CopyNaming::Compressed,
            }
        },
    }
}

fn find_by_glob(pattern: &str) -> Result<Vec<ComicFile>> {
    let files = glob_comic_files(pattern).context("Failed to read glob pattern")?;
    if files.is_empty() {
        println!("⚠️  No comic files found matching pattern: '{}'", pattern);
        println!("💡 Try patterns like:");
        println!("   - \"**/*Killer*.cbr\" (recursive search)");
        println!("   - \"/full/path/**/Killer*.cbr\" (absolute path)");
        println!("   - \"**/De Killer*.cbr\" (your specific case)");
    }
    Ok(files)
}

fn finish_message(report: &Report) -> String {
    let counts = format!(
        "({} processed, {} skipped)",
        report.images_processed, report.images_skipped
    );
    match report.outcome {
        Outcome::Compressed => format!("✅ Compressed {counts}"),
        Outcome::Converted => format!("⏭️ Format conversion (no recompression) {counts}"),
        Outcome::DryRun => format!("✅ DRY RUN {counts}"),
        Outcome::SkippedBelowThreshold => {
            format!("⏭️  Skipped - savings below threshold {counts}")
        }
    }
}

fn print_summary(stats: &HashMap<PathBuf, Result<Report, String>>, is_dry_run: bool) {
    println!("\n📊 Processing Summary:");
    if is_dry_run {
        println!("  (DRY RUN — no files were written)");
    }
    println!("=====================================================");

    let mut total_original = 0u64;
    let mut total_compressed = 0u64;
    let mut total_images = 0;
    let mut total_skipped = 0;
    let mut files_compressed = 0u32;
    let mut files_format_converted = 0u32;
    let mut files_status_skipped = 0u32;
    let mut files_with_errors = 0u32;

    for (path, result) in stats {
        let stat = match result {
            Ok(report) => report,
            Err(error) => {
                println!("  ❌ {} — {}", file_name(path), error);
                files_with_errors += 1;
                continue;
            }
        };

        let name = file_name(path);
        let output_name = stat
            .output_path
            .as_deref()
            .map_or_else(|| "unknown".to_string(), file_name);
        if stat.pages_dropped > 0 {
            println!(
                "  ⚠️  {} — {} page(s) could not be extracted",
                name, stat.pages_dropped
            );
        }

        let status = match stat.outcome {
            Outcome::Converted => Some("Format conversion (no recompression)"),
            Outcome::DryRun => Some("DRY RUN"),
            _ => None,
        };

        if stat.outcome == Outcome::SkippedBelowThreshold {
            if stat.images_processed == 0 && stat.images_skipped == 0 && stat.original_size > 0 {
                println!("  ⏭️  {} — No images found", name);
            } else if stat.images_processed == 0 && stat.images_skipped > 0 {
                let compressed_mb = stat.output_size as f64 / 1_048_576.0;
                println!(
                    "  ⏭️  {} — {} images kept as originals ({} MB → {:.1} MB)",
                    name,
                    stat.images_skipped,
                    stat.original_size as f64 / 1_048_576.0,
                    compressed_mb
                );
            } else {
                let savings_pct = if stat.original_size > 0 {
                    ((stat.original_size as f64 - stat.output_size as f64)
                        / stat.original_size as f64)
                        * 100.0
                } else {
                    0.0
                };
                println!("  ⏭️  {} — Savings {:.1}% below threshold ({:.1} MB → {:.1} MB, {} processed, {} skipped)",
                    name, savings_pct,
                    stat.original_size as f64 / 1_048_576.0,
                    stat.output_size as f64 / 1_048_576.0,
                    stat.images_processed, stat.images_skipped);
            }
            files_status_skipped += 1;
            total_original += stat.original_size;
            total_compressed += stat.output_size;
            total_images += stat.images_processed;
            total_skipped += stat.images_skipped;
        } else if let Some(status) = status {
            if stat.outcome == Outcome::DryRun {
                println!(
                    "  ⏭️  {} — {} ({} processed, {} skipped)",
                    name, status, stat.images_processed, stat.images_skipped
                );
                println!("     → {}", output_name);
            } else {
                println!(
                    "  ⏭️  {} — {} ({:.1} MB → {:.1} MB, {} processed, {} skipped)",
                    name,
                    status,
                    stat.original_size as f64 / 1_048_576.0,
                    stat.output_size as f64 / 1_048_576.0,
                    stat.images_processed,
                    stat.images_skipped
                );
                println!("     → {}", output_name);
            }
            files_format_converted += 1;
            total_original += stat.original_size;
            total_compressed += stat.output_size;
            total_images += stat.images_processed;
            total_skipped += stat.images_skipped;
        } else {
            let savings_pct = if stat.original_size > stat.output_size {
                ((stat.original_size - stat.output_size) as f64 / stat.original_size as f64) * 100.0
            } else if stat.original_size == stat.output_size {
                0.0
            } else {
                -((stat.output_size - stat.original_size) as f64 / stat.original_size as f64)
                    * 100.0
            };
            let diff_mb = if stat.original_size >= stat.output_size {
                (stat.original_size - stat.output_size) as f64 / 1_048_576.0
            } else {
                -((stat.output_size - stat.original_size) as f64 / 1_048_576.0)
            };
            println!(
                "  ✅ {} — {:.1}% savings ({:.1} MB {}, {} processed, {} skipped)",
                name,
                savings_pct,
                diff_mb.abs(),
                if diff_mb >= 0.0 { "saved" } else { "overhead" },
                stat.images_processed,
                stat.images_skipped
            );
            println!("     → {}", output_name);
            files_compressed += 1;
            total_original += stat.original_size;
            total_compressed += stat.output_size;
            total_images += stat.images_processed;
            total_skipped += stat.images_skipped;
        }
    }

    let overall_savings = if total_original > total_compressed {
        ((total_original - total_compressed) as f64 / total_original as f64) * 100.0
    } else {
        0.0
    };

    println!("\n  ── Files ──");
    println!("    Successfully compressed:       {}", files_compressed);
    if files_format_converted > 0 {
        let label = if is_dry_run {
            "Would process:   "
        } else {
            "Format converted:"
        };
        println!("    {label}              {files_format_converted}");
    }
    if files_status_skipped > 0 {
        println!(
            "    Skipped (no improvement):      {}",
            files_status_skipped
        );
    }
    if files_with_errors > 0 {
        println!("    With errors:                   {}", files_with_errors);
    }

    println!("\n  ── Images ──");
    println!("    Processed:  {}", total_images);
    println!("    Skipped:    {}", total_skipped);

    println!("\n  ── Size ──");
    let total_savings_mb = total_original.saturating_sub(total_compressed) as f64 / 1_048_576.0;
    println!(
        "    Original:    {:.2} MB",
        total_original as f64 / 1_048_576.0
    );
    // A dry run writes nothing, so it has no savings to report.
    if !is_dry_run {
        println!(
            "    Compressed:  {:.2} MB",
            total_compressed as f64 / 1_048_576.0
        );
        if total_original > total_compressed {
            println!(
                "    Saved:       {:.2} MB ({:.1}% reduction)",
                total_savings_mb, overall_savings
            );
        } else {
            println!("    No reduction achieved");
        }
    }

    if files_status_skipped > 0 {
        println!(
            "\n  💡 {} file(s) skipped — compression offered no benefit.",
            files_status_skipped
        );
    }

    if files_with_errors > 0 {
        println!("\n  ⚠️  {} file(s) had errors.", files_with_errors);
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
