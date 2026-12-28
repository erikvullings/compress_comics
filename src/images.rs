use crate::compress::Context;
use crate::error::{Error, Result};
use crate::options::{ImageResizeMode, Landscape, Options, OutputFormat};
use image::{GenericImageView, ImageReader};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use walkdir::WalkDir;

macro_rules! err {
    ($($arg:tt)*) => { Error::Image(format!($($arg)*)) };
}

fn files(dir: &Path) -> Vec<PathBuf> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .collect()
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

const ENCODABLE: &[&str] = &["jpg", "jpeg", "png", "bmp", "tiff", "tif", "jp2"];

/// Whether the extracted comic holds anything a reader could show.
pub(crate) fn has_pages(dir: &Path) -> bool {
    files(dir)
        .iter()
        .any(|p| has_extension(p, ENCODABLE) || has_extension(p, &["webp", "gif", "avif", "jxl"]))
}

/// Where each image's results go.
struct Outputs {
    main: PathBuf,
    second: PathBuf,
}

/// Choose unique output names up front, so that `p.jpg` and `p.png` cannot both
/// become `p.webp`. Names are compared without case for macOS and Windows.
fn plan_outputs(all: &[PathBuf], sources: &[&PathBuf], extension: &str) -> Vec<Outputs> {
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let mut taken: HashSet<String> = all.iter().map(|p| key(p)).collect();

    sources
        .iter()
        .map(|source| {
            let stem = source.file_stem().unwrap_or_default().to_string_lossy();
            let original = source.extension().unwrap_or_default().to_string_lossy();
            let mut claim = |preferred: String, own: Option<&Path>| {
                let mut candidate = source.with_file_name(format!("{preferred}.{extension}"));
                if own.is_some_and(|own| key(own) == key(&candidate)) {
                    return own.map(Path::to_path_buf).unwrap_or(candidate);
                }
                let mut n = 1;
                while !taken.insert(key(&candidate)) {
                    n += 1;
                    candidate =
                        source.with_file_name(format!("{preferred}_{original}{n}.{extension}"));
                }
                candidate
            };
            Outputs {
                main: claim(stem.to_string(), Some(source)),
                second: claim(format!("{stem}_s2"), None),
            }
        })
        .collect()
}

/// Re-encode the images below `dir` in place, returning (processed, skipped).
pub(crate) fn process_images(
    dir: &Path,
    options: &Options,
    ctx: &Context,
) -> Result<(usize, usize)> {
    let all = files(dir);
    let sources: Vec<&PathBuf> = all.iter().filter(|p| has_extension(p, ENCODABLE)).collect();
    let outputs = plan_outputs(&all, &sources, options.format.extension());
    let processed = AtomicUsize::new(0);
    let skipped = AtomicUsize::new(0);

    sources
        .par_iter()
        .zip(outputs.par_iter())
        .try_for_each(|(source, output)| -> Result<()> {
            ctx.check_cancelled()?;
            match process_single_image(source, output, options) {
                Ok(()) => processed.fetch_add(1, Ordering::Relaxed),
                // A failed write could leave a truncated page behind.
                Err(e @ Error::Io(_)) => return Err(e),
                Err(e) => {
                    ctx.warn(format!(
                        "Failed to process image {}: {e}. Skipping...",
                        source.display()
                    ));
                    skipped.fetch_add(1, Ordering::Relaxed)
                }
            };
            let done = processed.load(Ordering::Relaxed) + skipped.load(Ordering::Relaxed);
            ctx.percent((30 + done * 50 / sources.len()) as u8);
            Ok(())
        })?;

    Ok((processed.into_inner(), skipped.into_inner()))
}

fn encode_image(img: &image::DynamicImage, format: OutputFormat, quality: u8) -> Result<Vec<u8>> {
    match format {
        OutputFormat::Webp => {
            let rgb_img = img.to_rgb8();
            let (width, height) = rgb_img.dimensions();
            let encoder = webp::Encoder::from_rgb(&rgb_img, width, height);
            // `encode` panics on sides over 16383 px.
            let memory = encoder
                .encode_simple(false, quality as f32)
                .map_err(|e| err!("WebP encoding failed: {:?}", e))?;
            Ok(memory.to_vec())
        }
        OutputFormat::Png => {
            let mut buf = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut buf, img.width(), img.height());
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| err!("PNG encoding failed: {:?}", e))?;
                writer
                    .write_image_data(img.to_rgb8().as_raw())
                    .map_err(|e| err!("PNG encoding failed: {:?}", e))?;
            }
            Ok(buf)
        }
        OutputFormat::Jpeg => {
            let rgb = img.to_rgb8();
            let mut buf = Vec::new();
            let q = quality.clamp(1, 100);
            let encoder = jpeg_encoder::Encoder::new(&mut buf, q);
            encoder
                .encode(
                    rgb.as_raw(),
                    rgb.width() as u16,
                    rgb.height() as u16,
                    jpeg_encoder::ColorType::Rgb,
                )
                .map_err(|e| err!("JPEG encoding failed: {:?}", e))?;
            Ok(buf)
        }
    }
}

fn resize_for_image(img: &image::DynamicImage, args: &Options) -> (u32, u32) {
    let (width, height) = img.dimensions();
    match args.resize_mode {
        ImageResizeMode::Height => {
            let new_height = args.target_height;
            let new_width = (new_height as f32 * (width as f32 / height as f32)) as u32;
            (new_width, new_height)
        }
        ImageResizeMode::Width => {
            let new_width = args.max_dimension;
            let new_height = (new_width as f32 * (height as f32 / width as f32)) as u32;
            (new_width, new_height)
        }
        ImageResizeMode::Largest => {
            let scale = (args.target_height as f32 / height as f32)
                .min(args.max_dimension as f32 / width as f32);
            (
                (width as f32 * scale) as u32,
                (height as f32 * scale) as u32,
            )
        }
        ImageResizeMode::Smallest => {
            let scale = (args.target_height as f32 / height as f32)
                .max(args.max_dimension as f32 / width as f32);
            (
                (width as f32 * scale) as u32,
                (height as f32 * scale) as u32,
            )
        }
    }
}

fn process_single_image(image_path: &Path, output: &Outputs, args: &Options) -> Result<()> {
    // Skip compression: keep image as-is
    if args.skip_compression {
        return Ok(());
    }

    if has_extension(image_path, &["jp2"]) {
        return process_jp2(image_path, output, args);
    }

    let img = ImageReader::open(image_path)?.decode()?;
    let original_size = fs::metadata(image_path)?.len();

    let (width, height) = img.dimensions();

    // Handle rotate-landscape or split-landscape
    let (main_img, second_img) = if args.landscape == Landscape::Rotate
        && width as f32 / height as f32 > 1.5
    {
        (img.rotate90(), None)
    } else if args.landscape == Landscape::Split && width as f32 / height as f32 > 1.5 {
        let half_width = width / 2;
        let left: image::DynamicImage = img.crop_imm(0, 0, half_width, height);
        let right: image::DynamicImage = img.crop_imm(half_width, 0, width - half_width, height);
        (left, Some(right))
    } else {
        (img, None)
    };

    // Resize and encode the main image
    let (new_width, new_height) = resize_for_image(&main_img, args);
    let resized = main_img.resize(new_width, new_height, image::imageops::FilterType::Lanczos3);
    let encoded = encode_image(&resized, args.format, args.quality)?;

    if encoded.len() >= original_size as usize {
        return Err(err!(
            "{} compression didn't reduce file size",
            format!("{:?}", args.format).to_uppercase()
        ));
    }

    // The second half of a split page is written first and accepted at any size,
    // so the source survives if that fails.
    if let Some(second) = second_img {
        let (sw, sh) = resize_for_image(&second, args);
        let resized = second.resize(sw, sh, image::imageops::FilterType::Lanczos3);
        fs::write(
            &output.second,
            encode_image(&resized, args.format, args.quality)?,
        )?;
    }

    fs::write(&output.main, encoded)?;
    remove_source(image_path, &output.main)?;

    Ok(())
}

#[cfg(feature = "jpeg2k")]
fn process_jp2(image_path: &Path, output: &Outputs, args: &Options) -> Result<()> {
    let jp2_img = jpeg2k::Image::from_file(image_path)
        .map_err(|e| err!("Failed to open JPEG 2000 image: {:?}", e))?;
    let pixels = jp2_img
        .get_pixels(None)
        .map_err(|e| err!("Failed to get JPEG 2000 pixels: {:?}", e))?;

    let (rgb_data, width, height) = match pixels.data {
        jpeg2k::ImagePixelData::Rgb8(data) => (data, pixels.width, pixels.height),
        jpeg2k::ImagePixelData::Rgba8(data) => {
            let mut rgb = Vec::with_capacity(pixels.width as usize * pixels.height as usize * 3);
            for i in (0..data.len()).step_by(4) {
                if i + 2 < data.len() {
                    rgb.push(data[i]);
                    rgb.push(data[i + 1]);
                    rgb.push(data[i + 2]);
                }
            }
            (rgb, pixels.width, pixels.height)
        }
        jpeg2k::ImagePixelData::L8(data) => {
            let img = image::DynamicImage::ImageLuma8(
                image::GrayImage::from_raw(pixels.width, pixels.height, data.clone())
                    .ok_or_else(|| err!("Failed to create grayscale image from JPEG 2000 data"))?,
            );
            let output_path = &output.main;
            let encoded = encode_image(&img, args.format, args.quality)?;
            if encoded.len() >= fs::metadata(image_path)?.len() as usize {
                return Err(err!("compression didn't reduce file size"));
            }
            fs::write(output_path, encoded)?;
            remove_source(image_path, &output.main)?;
            return Ok(());
        }
        _ => return Err(err!("Unsupported JPEG 2000 pixel format")),
    };

    // Apply ICC profile for color management
    let icc_path = image_path.with_extension("icc");
    let rgb_data = if icc_path.exists() {
        let icc_data =
            fs::read(&icc_path).map_err(|e| err!("Failed to read ICC profile: {:?}", e))?;
        let source_profile = moxcms::ColorProfile::new_from_slice(&icc_data)
            .map_err(|e| err!("Failed to load ICC profile: {:?}", e))?;
        let dest_profile = moxcms::ColorProfile::new_srgb();
        let transform = source_profile
            .create_transform_8bit(
                moxcms::Layout::Rgb,
                &dest_profile,
                moxcms::Layout::Rgb,
                moxcms::TransformOptions::default(),
            )
            .map_err(|e| err!("Failed to create color transform: {:?}", e))?;

        let mut transformed = vec![0u8; rgb_data.len()];
        let img_width = width as usize;
        for chunk in rgb_data
            .chunks_exact(img_width * 3)
            .zip(transformed.chunks_exact_mut(img_width * 3))
        {
            transform
                .transform(chunk.0, chunk.1)
                .map_err(|e| err!("Color transform failed: {:?}", e))?;
        }
        transformed
    } else {
        rgb_data
    };

    // Clean up ICC profile file
    let _ = fs::remove_file(&icc_path);

    let img = image::DynamicImage::ImageRgb8(
        image::RgbImage::from_raw(width, height, rgb_data)
            .ok_or_else(|| err!("Failed to create RGB image from transformed JPEG 2000 data"))?,
    );

    let output_path = &output.main;
    let encoded = encode_image(&img, args.format, args.quality)?;

    // For JP2, always produce output (ICC color management takes priority over size)
    fs::write(output_path, encoded)?;
    remove_source(image_path, &output.main)?;
    Ok(())
}

#[cfg(not(feature = "jpeg2k"))]
fn process_jp2(_: &Path, _: &Outputs, _: &Options) -> Result<()> {
    Err(Error::FormatDisabled("JPEG 2000"))
}

fn remove_source(source: &Path, output: &Path) -> Result<()> {
    if source != output {
        fs::remove_file(source)?;
    }
    Ok(())
}
