# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

compress_comics is a high-performance Rust CLI application for compressing comic book files (CBR/CBZ/PDF) with parallel processing. It converts images to WebP format for optimal file size reduction while maintaining visual quality.

## Common Development Commands

### Building
```bash
cargo build --release     # Production build with optimizations
cargo check               # Fast compile check without building
```

### Testing
```bash
cargo test                # Run tests
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

### Running
```bash
cargo run -- [ARGS]      # Run with arguments
./target/release/compress_comics [ARGS]  # Run release binary directly
```

### Documentation
```bash
cargo doc --open          # Generate and open documentation
```

## Architecture Overview

A library crate with a thin CLI on top.

- `src/lib.rs` - public API: `compress(path, &Options, progress, &cancel) -> Result<Report>`
- `src/compress.rs` - orchestration, `.cbr` (ZIP) creation, temp-file-then-rename replacement
- `src/options.rs`, `src/error.rs` - options and the `thiserror` error type
- `src/discover.rs` - file type detection, folder and glob search
- `src/extract/` - ZIP and RAR in `mod.rs`; `pdf.rs`, `epub.rs` (cargo features)
- `src/images.rs` - parallel resize and encode
- `src/main.rs` - clap, indicatif, summary output; the only user of `anyhow` and `println!`
- `tests/compress.rs` - integration tests

### Key Dependencies

- **rayon** - Work-stealing parallelism for processing multiple files/images
- **image** - Image loading, resizing (Lanczos3), and format conversion
- **webp** - WebP encoding with configurable quality
- **zip** - CBZ extraction and CBR creation
- **rars** - Pure-Rust RAR extraction for true CBR files (UnRAR is avoided: its licence, and C++ code)
- **lopdf** - PDF parsing and embedded image extraction
- **glob** - Pattern matching for file selection
- **walkdir** - Recursive directory traversal for finding comic files
- **indicatif** - Progress bars with Docker-style multi-file display
- **clap** - Command-line argument parsing (derive API)
- **tempfile** - Secure temporary directory management
- **thiserror** - Library errors
- **anyhow** - Error handling in the CLI

### Processing Flow

1. **Discovery**: Find comic files in input path
2. **Parallel Processing**: Process multiple files simultaneously
3. **Extraction**: Extract images to temporary directory based on format
4. **Image Processing**: Resize and convert to WebP in parallel
5. **Archive Creation**: Package processed images into CBR format
6. **File Management**: Handle renaming logic if --rename-original is used

### Special Features

- **Smart Compression**: Only applies WebP if it reduces file size
- **Intelligent File Preservation**: Skips compression when savings are below threshold (preserves RAR compression benefits)
- **Glob Pattern Support**: Select files using patterns like "ABC*.cbr" via `glob_comic_files()`
- **Robust Error Handling**: Continues processing even with corrupt images, logging warnings
- **Aspect Ratio Handling**: Detects two-page spreads (aspect ratio > 1.3)
- **Multi-format PDF Support**: Handles JPEG, PNG, CMYK, and raw image data
- **Universal Output**: Always outputs CBR format regardless of input
- **Progress Visualization**: Multi-file progress display similar to Docker

## Performance Optimizations

- Parallel file processing using rayon
- Parallel image processing within each file
- Work-stealing thread pool for load balancing
- Temporary directory cleanup
- Release profile: LTO, single codegen unit, panic=abort, binary stripping (~20-30% size reduction)
- Minimal image crate features (png, jpeg only) to reduce build time and binary size

## Installation

```bash
cargo install compress_comics   # Install from crates.io
```