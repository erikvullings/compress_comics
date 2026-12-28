use crate::compress::Context;
use crate::error::{Error, Result};
use std::fs;
use std::path::{Path, PathBuf};

macro_rules! err {
    ($($arg:tt)*) => { Error::Extract(format!($($arg)*)) };
}

fn is_jp2(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jp2"))
}

fn resize_mask(mask: image::GrayImage, width: u32, height: u32) -> image::GrayImage {
    if mask.dimensions() == (width, height) {
        return mask;
    }
    image::imageops::resize(&mask, width, height, image::imageops::FilterType::Nearest)
}

/// The stream's filter, also when written as a one-element array.
fn filter_name(stream: &lopdf::Stream) -> Option<&[u8]> {
    match stream.dict.get(b"Filter").ok()? {
        lopdf::Object::Name(name) => Some(name),
        lopdf::Object::Array(filters) if filters.len() == 1 => filters[0].as_name().ok(),
        // A filter chain is not supported.
        _ => Some(b"unsupported"),
    }
}

/// Predictors are not undone, so such data would decode to garbage.
fn has_predictor(stream: &lopdf::Stream) -> bool {
    stream
        .dict
        .get(b"DecodeParms")
        .ok()
        .and_then(|p| match p {
            lopdf::Object::Array(a) => a.first()?.as_dict().ok(),
            other => other.as_dict().ok(),
        })
        .and_then(|d| d.get(b"Predictor").ok()?.as_i64().ok())
        .is_some_and(|predictor| predictor > 1)
}

/// Name, image and optional soft mask of one image drawn on a page.
type Layer = (String, (u32, u16), Option<(u32, u16)>);

/// The page's XObject dictionary. `Resources` may be indirect or inherited.
fn page_xobjects(doc: &lopdf::Document, page: lopdf::ObjectId) -> Option<&lopdf::Dictionary> {
    let mut node = doc.get_dictionary(page).ok()?;
    // Bounded in case of a cyclic `Parent` chain.
    for _ in 0..32 {
        if let Ok(resources) = node.get(b"Resources") {
            let resources = doc.dereference(resources).ok()?.1.as_dict().ok()?;
            let xobject = resources.get(b"XObject").ok()?;
            return doc.dereference(xobject).ok()?.1.as_dict().ok();
        }
        let parent = node.get(b"Parent").ok()?.as_reference().ok()?;
        node = doc.get_dictionary(parent).ok()?;
    }
    None
}

#[cfg(feature = "jpeg2k")]
fn decode_jp2_rgb(path: &Path) -> Result<image::RgbImage> {
    let jp2 = jpeg2k::Image::from_file(path)
        .map_err(|e| err!("JP2 decode failed {}: {:?}", path.display(), e))?;
    let px = jp2
        .get_pixels(None)
        .map_err(|e| err!("JP2 get_pixels failed {}: {:?}", path.display(), e))?;
    let (w, h) = (px.width, px.height);
    let rgb = match px.data {
        jpeg2k::ImagePixelData::Rgb8(d) => d,
        jpeg2k::ImagePixelData::Rgba8(d) => d.chunks(4).flat_map(|c| [c[0], c[1], c[2]]).collect(),
        jpeg2k::ImagePixelData::L8(d) => d.iter().flat_map(|&v| [v, v, v]).collect(),
        _ => return Err(err!("Unsupported JP2 pixel format in {}", path.display())),
    };
    image::RgbImage::from_raw(w, h, rgb)
        .ok_or_else(|| err!("Failed to build RgbImage from {}", path.display()))
}

#[cfg(not(feature = "jpeg2k"))]
fn decode_jp2_rgb(_: &Path) -> Result<image::RgbImage> {
    Err(Error::FormatDisabled("JPEG 2000"))
}

#[cfg(feature = "jpeg2k")]
fn decode_jp2_luma(path: &Path) -> Result<image::GrayImage> {
    let jp2 = jpeg2k::Image::from_file(path)
        .map_err(|e| err!("JP2 decode failed {}: {:?}", path.display(), e))?;
    let px = jp2
        .get_pixels(None)
        .map_err(|e| err!("JP2 get_pixels failed {}: {:?}", path.display(), e))?;
    let (w, h) = (px.width, px.height);
    let gray = match px.data {
        jpeg2k::ImagePixelData::L8(d) => d,
        jpeg2k::ImagePixelData::Rgb8(d) => d
            .chunks(3)
            .map(|c| (0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32) as u8)
            .collect(),
        jpeg2k::ImagePixelData::Rgba8(d) => d
            .chunks(4)
            .map(|c| (0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32) as u8)
            .collect(),
        _ => return Err(err!("Unsupported JP2 pixel format in {}", path.display())),
    };
    image::GrayImage::from_raw(w, h, gray)
        .ok_or_else(|| err!("Failed to build GrayImage from {}", path.display()))
}

#[cfg(not(feature = "jpeg2k"))]
fn decode_jp2_luma(_: &Path) -> Result<image::GrayImage> {
    Err(Error::FormatDisabled("JPEG 2000"))
}

pub(super) fn extract_pdf_archive(
    pdf_path: &Path,
    temp_dir: &Path,
    ctx: &Context,
) -> Result<usize> {
    use lopdf::{Document, Object};

    let doc = Document::load(pdf_path).map_err(|e| err!("Failed to load PDF: {:?}", e))?;

    let pages = doc.get_pages();

    // Decode a JP2 or standard image file into an RgbImage
    fn decode_to_rgb(path: &Path) -> Result<image::RgbImage> {
        if is_jp2(path) {
            decode_jp2_rgb(path)
        } else {
            Ok(image::ImageReader::open(path)?.decode()?.into_rgb8())
        }
    }

    // Decode a JP2 or standard image as grayscale (used for SMask alpha)
    fn decode_to_luma(path: &Path) -> Result<image::GrayImage> {
        if is_jp2(path) {
            decode_jp2_luma(path)
        } else {
            Ok(image::ImageReader::open(path)?.decode()?.into_luma8())
        }
    }

    // Porter-Duff OVER: result = overlay * a + base * (1 - a).
    // PDF SMask semantics: alpha=1 → overlay opaque (replaces base),
    // alpha=0 → overlay transparent (base shows). For IA's MRC pages, the
    // JBIG2 mask is binary: 255 where the foreground layer (ink/text)
    // should show, 0 where the background (photo) should show.
    fn composite_over(
        base: &mut image::RgbImage,
        overlay: &image::RgbImage,
        alpha: &image::GrayImage,
    ) {
        let (w, h) = (base.width(), base.height());
        for y in 0..h {
            for x in 0..w {
                let a = alpha.get_pixel(x, y).0[0];
                if a == 0 {
                    continue;
                }
                if a == 255 {
                    base.put_pixel(x, y, *overlay.get_pixel(x, y));
                    continue;
                }
                let af = a as f32 / 255.0;
                let [br, bg, bb] = base.get_pixel(x, y).0;
                let [or, og, ob] = overlay.get_pixel(x, y).0;
                let nr = (or as f32 * af + br as f32 * (1.0 - af)).round() as u8;
                let ng = (og as f32 * af + bg as f32 * (1.0 - af)).round() as u8;
                let nb = (ob as f32 * af + bb as f32 * (1.0 - af)).round() as u8;
                base.put_pixel(x, y, image::Rgb([nr, ng, nb]));
            }
        }
    }

    // Extract a stream to a file; returns empty PathBuf for unsupported filters.
    fn extract_stream(
        stream: &lopdf::Stream,
        doc: &Document,
        temp_dir: &Path,
        ref_id: &(u32, u16),
    ) -> Result<PathBuf> {
        let base = format!("img_{:04}_{:04}", ref_id.0, ref_id.1);
        let (path, _) = extract_image_from_stream_to(stream, doc, temp_dir, ref_id, &base)?;
        Ok(path)
    }

    // Decode a JBIG2-encoded stream (PDF-embedded, no file header) into a binary GrayImage.
    // PDF embeds JBIG2 using the "embedded" organization defined in Annex D.3.
    // Returns None if decoding fails (caller will skip compositing and use base alone).
    fn decode_jbig2_mask(data: &[u8], width: u32, height: u32) -> Option<image::GrayImage> {
        struct LumaDecoder {
            buf: Vec<u8>,
        }
        impl hayro_jbig2::Decoder for LumaDecoder {
            fn push_pixel(&mut self, black: bool) {
                self.buf.push(if black { 0 } else { 255 });
            }
            fn push_pixel_chunk(&mut self, black: bool, chunk_count: u32) {
                let luma = if black { 0 } else { 255 };
                self.buf
                    .extend(std::iter::repeat_n(luma, chunk_count as usize * 8));
            }
            fn next_line(&mut self) {}
        }

        let img = hayro_jbig2::Image::new_embedded(data, None).ok()?;
        let (pw, ph) = (img.width(), img.height());
        let mut dec = LumaDecoder {
            buf: Vec::with_capacity((pw * ph) as usize),
        };
        img.decode(&mut dec).ok()?;
        // The decoder may emit trailing pad bytes past image width; truncate.
        dec.buf.truncate((pw * ph) as usize);
        let gray = image::GrayImage::from_raw(pw, ph, dec.buf)?;
        if pw != width || ph != height {
            Some(image::imageops::resize(
                &gray,
                width,
                height,
                image::imageops::FilterType::Nearest,
            ))
        } else {
            Some(gray)
        }
    }

    let mut dropped = 0;

    for (page_num, (_, page_object_id)) in pages.iter().enumerate() {
        ctx.check_cancelled()?;
        // Collect: (name, image_ref, optional_smask_ref) for non-SMask images, sorted by name
        let mut smask_ref_ids: std::collections::HashSet<(u32, u16)> =
            std::collections::HashSet::new();
        let mut layers: Vec<Layer> = Vec::new();

        if let Some(xobject) = page_xobjects(&doc, *page_object_id) {
            for (_name, obj_ref) in xobject.iter() {
                if let Object::Reference(ref_id) = obj_ref {
                    if let Ok(Object::Stream(stream)) = doc.get_object(*ref_id) {
                        if let Ok(Object::Reference(smask_id)) = stream.dict.get(b"SMask") {
                            smask_ref_ids.insert(*smask_id);
                        }
                    }
                }
            }
            for (name, obj_ref) in xobject.iter() {
                if let Object::Reference(ref_id) = obj_ref {
                    if smask_ref_ids.contains(ref_id) {
                        continue;
                    }
                    if let Ok(Object::Stream(stream)) = doc.get_object(*ref_id) {
                        if let Ok(Object::Name(subtype)) = stream.dict.get(b"Subtype") {
                            if subtype == b"Image" {
                                let smask = stream.dict.get(b"SMask").ok().and_then(|o| {
                                    if let Object::Reference(id) = o {
                                        Some(*id)
                                    } else {
                                        None
                                    }
                                });
                                layers.push((
                                    String::from_utf8_lossy(name).into_owned(),
                                    *ref_id,
                                    smask,
                                ));
                            }
                        }
                    }
                }
            }
        }

        if layers.is_empty() {
            dropped += 1;
            continue;
        }
        layers.sort_by(|a, b| a.0.cmp(&b.0));

        let output_num = page_num + 1;
        let out_path = temp_dir.join(format!("page_{:04}.png", output_num));

        // Decode all layers and composite bottom-to-top
        let mut composite: Option<image::RgbImage> = None;

        let mut incomplete = false;

        for (_, ref_id, smask_ref) in &layers {
            let layer_rgb = if let Ok(Object::Stream(stream)) = doc.get_object(*ref_id) {
                let path = extract_stream(stream, &doc, temp_dir, ref_id)?;
                if path == PathBuf::new() {
                    incomplete = true;
                    continue;
                }
                let rgb = decode_to_rgb(&path)?;
                let _ = fs::remove_file(&path);
                let _ = fs::remove_file(path.with_extension("icc"));
                rgb
            } else {
                continue;
            };

            let (w, h) = (layer_rgb.width(), layer_rgb.height());

            // Get alpha mask for this layer (if it has an SMask)
            let alpha: Option<image::GrayImage> = if let Some(smask_id) = smask_ref {
                if let Ok(Object::Stream(smask_stream)) = doc.get_object(*smask_id) {
                    let filter = smask_stream.dict.get(b"Filter").ok().and_then(|o| {
                        if let Object::Name(n) = o {
                            Some(n.clone())
                        } else {
                            None
                        }
                    });
                    match filter.as_deref() {
                        Some(b"JBIG2Decode") => decode_jbig2_mask(&smask_stream.content, w, h),
                        _ => {
                            // Try extracting via the normal path (JPXDecode etc.)
                            let path = extract_stream(smask_stream, &doc, temp_dir, smask_id)?;
                            if path == PathBuf::new() {
                                None
                            } else {
                                let gray = decode_to_luma(&path).ok();
                                let _ = fs::remove_file(&path);
                                let _ = fs::remove_file(path.with_extension("icc"));
                                gray
                            }
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };

            match (&mut composite, alpha) {
                (None, None) => {
                    // Base layer, fully opaque — use directly
                    composite = Some(layer_rgb);
                }
                (None, Some(alpha)) => {
                    // Base layer with mask: composite over white
                    let alpha = resize_mask(alpha, w, h);
                    let mut base = image::RgbImage::from_pixel(w, h, image::Rgb([255u8, 255, 255]));
                    composite_over(&mut base, &layer_rgb, &alpha);
                    composite = Some(base);
                }
                (Some(ref mut base), None) => {
                    // Overlay, fully opaque — paint over base entirely.
                    // Pages built from strips or tiles lose content here.
                    incomplete = true;
                    *base = layer_rgb;
                }
                (Some(ref mut base), Some(alpha)) => {
                    // Overlay with mask: composite over existing base
                    let (bw, bh) = (base.width(), base.height());
                    let layer_rgb = if layer_rgb.width() != bw || layer_rgb.height() != bh {
                        image::imageops::resize(
                            &layer_rgb,
                            bw,
                            bh,
                            image::imageops::FilterType::Lanczos3,
                        )
                    } else {
                        layer_rgb
                    };
                    let alpha = resize_mask(alpha, bw, bh);
                    composite_over(base, &layer_rgb, &alpha);
                }
            }
        }

        if let Some(img) = composite {
            img.save(&out_path)
                .map_err(|e| err!("save page {} failed: {:?}", output_num, e))?;
        } else {
            incomplete = true;
        }
        if incomplete {
            dropped += 1;
        }
    }

    Ok(dropped)
}

fn extract_image_from_stream_to(
    stream: &lopdf::Stream,
    _doc: &lopdf::Document,
    temp_dir: &Path,
    _ref_id: &(u32, u16),
    base_name: &str,
) -> Result<(PathBuf, usize)> {
    // Get image properties
    let width = stream
        .dict
        .get(b"Width")
        .ok()
        .and_then(|obj| obj.as_i64().ok())
        .unwrap_or(0);

    let height = stream
        .dict
        .get(b"Height")
        .ok()
        .and_then(|obj| obj.as_i64().ok())
        .unwrap_or(0);

    let bits_per_component = stream
        .dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|obj| obj.as_i64().ok())
        .unwrap_or(8) as u32;

    // Check the filter to determine image format
    if let Some(filter) = filter_name(stream) {
        match filter {
            b"DCTDecode" => {
                let output_path = temp_dir.join(format!("{}.jpg", base_name));
                fs::write(&output_path, &stream.content)
                    .map_err(|e| err!("Failed to save JPEG image: {:?}", e))?;
                Ok((output_path, 0))
            }
            b"FlateDecode" if !has_predictor(stream) => {
                extract_flate_decoded_image(
                    stream,
                    temp_dir,
                    base_name,
                    width as u32,
                    height as u32,
                    bits_per_component,
                )?;
                let output_path = temp_dir.join(format!("{}.png", base_name));
                Ok((
                    if output_path.exists() {
                        output_path
                    } else {
                        PathBuf::new()
                    },
                    0,
                ))
            }
            b"CCITTFaxDecode" => Ok((PathBuf::new(), 0)),
            b"JPXDecode" => {
                let output_path = temp_dir.join(format!("{}.jp2", base_name));
                fs::write(&output_path, &stream.content)
                    .map_err(|e| err!("Failed to save JPEG 2000 image: {:?}", e))?;
                // Extract ICC profile if present
                extract_icc_profile_to(stream, _doc, temp_dir, base_name)?;
                Ok((output_path, 0))
            }
            _ => Ok((PathBuf::new(), 0)),
        }
    } else {
        // No filter - raw image data
        extract_raw_image(
            stream,
            temp_dir,
            base_name,
            width as u32,
            height as u32,
            bits_per_component,
        )?;
        let output_path = temp_dir.join(format!("{}.png", base_name));
        Ok((
            if output_path.exists() {
                output_path
            } else {
                PathBuf::new()
            },
            0,
        ))
    }
}

fn extract_flate_decoded_image(
    stream: &lopdf::Stream,
    temp_dir: &Path,
    base_name: &str,
    width: u32,
    height: u32,
    bits_per_component: u32,
) -> Result<()> {
    use flate2::read::ZlibDecoder;
    use lopdf::Object;
    use std::io::Read;

    let mut decoder = ZlibDecoder::new(stream.content.as_slice());
    let mut decompressed_data = Vec::new();
    decoder
        .read_to_end(&mut decompressed_data)
        .map_err(|e| err!("Failed to decompress image data: {:?}", e))?;

    let color_space = stream
        .dict
        .get(b"ColorSpace")
        .ok()
        .and_then(|obj| match obj {
            Object::Name(name) => Some(name.as_slice()),
            _ => None,
        });

    let output_path = temp_dir.join(format!("{}.png", base_name));

    match (color_space, bits_per_component) {
        (Some(b"DeviceRGB"), 8) => {
            let img = image::RgbImage::from_raw(width, height, decompressed_data)
                .ok_or_else(|| err!("Failed to create RGB image from raw data"))?;
            image::DynamicImage::ImageRgb8(img)
                .save(&output_path)
                .map_err(|e| err!("Failed to save PNG image: {:?}", e))?;
        }
        (Some(b"DeviceGray"), 8) => {
            let img = image::GrayImage::from_raw(width, height, decompressed_data)
                .ok_or_else(|| err!("Failed to create grayscale image from raw data"))?;
            image::DynamicImage::ImageLuma8(img)
                .save(&output_path)
                .map_err(|e| err!("Failed to save PNG image: {:?}", e))?;
        }
        (Some(b"DeviceCMYK"), 8) => {
            if decompressed_data.len() == (width * height * 4) as usize {
                let mut rgb_data = Vec::with_capacity((width * height * 3) as usize);
                for chunk in decompressed_data.chunks(4) {
                    let c = chunk[0] as f32 / 255.0;
                    let m = chunk[1] as f32 / 255.0;
                    let y = chunk[2] as f32 / 255.0;
                    let k = chunk[3] as f32 / 255.0;
                    let r = ((1.0 - c) * (1.0 - k) * 255.0) as u8;
                    let g = ((1.0 - m) * (1.0 - k) * 255.0) as u8;
                    let b = ((1.0 - y) * (1.0 - k) * 255.0) as u8;
                    rgb_data.extend_from_slice(&[r, g, b]);
                }
                let img = image::RgbImage::from_raw(width, height, rgb_data)
                    .ok_or_else(|| err!("Failed to create RGB image from CMYK data"))?;
                image::DynamicImage::ImageRgb8(img)
                    .save(&output_path)
                    .map_err(|e| err!("Failed to save PNG image: {:?}", e))?;
            } else {
                return Err(err!("CMYK data size mismatch"));
            }
        }
        _ => {
            return Ok(());
        }
    }

    Ok(())
}

fn extract_raw_image(
    stream: &lopdf::Stream,
    temp_dir: &Path,
    base_name: &str,
    width: u32,
    height: u32,
    bits_per_component: u32,
) -> Result<()> {
    use lopdf::Object;

    let color_space = stream
        .dict
        .get(b"ColorSpace")
        .ok()
        .and_then(|obj| match obj {
            Object::Name(name) => Some(name.as_slice()),
            _ => None,
        });

    let output_path = temp_dir.join(format!("{}.png", base_name));

    match (color_space, bits_per_component) {
        (Some(b"DeviceRGB"), 8) => {
            let img = image::RgbImage::from_raw(width, height, stream.content.clone())
                .ok_or_else(|| err!("Failed to create RGB image from raw data"))?;
            image::DynamicImage::ImageRgb8(img)
                .save(&output_path)
                .map_err(|e| err!("Failed to save PNG image: {:?}", e))?;
        }
        (Some(b"DeviceGray"), 8) => {
            let img = image::GrayImage::from_raw(width, height, stream.content.clone())
                .ok_or_else(|| err!("Failed to create grayscale image from raw data"))?;
            image::DynamicImage::ImageLuma8(img)
                .save(&output_path)
                .map_err(|e| err!("Failed to save PNG image: {:?}", e))?;
        }
        _ => {
            return Ok(());
        }
    }

    Ok(())
}

fn extract_icc_profile_to(
    stream: &lopdf::Stream,
    doc: &lopdf::Document,
    temp_dir: &Path,
    base_name: &str,
) -> Result<()> {
    use lopdf::Object;

    if let Ok(Object::Array(arr)) = stream.dict.get(b"ColorSpace") {
        for i in 0..arr.len() {
            let is_iccbased = match &arr[i] {
                Object::Name(name) => name.as_slice() == b"ICCBased",
                Object::Reference(ref_id) => {
                    if let Ok(Object::Name(name)) = doc.get_object(*ref_id) {
                        name.as_slice() == b"ICCBased"
                    } else {
                        false
                    }
                }
                _ => false,
            };

            if is_iccbased && i + 1 < arr.len() {
                let profile_ref = match &arr[i + 1] {
                    Object::Reference(ref_id) => *ref_id,
                    _ => continue,
                };

                if let Ok(Object::Stream(profile_stream)) = doc.get_object(profile_ref) {
                    let icc_path = temp_dir.join(format!("{}.icc", base_name));
                    let _ = fs::write(&icc_path, &profile_stream.content);
                    return Ok(());
                }
            }
        }
    }

    // Also check for simple reference
    if let Ok(Object::Reference(colorspace_ref)) = stream.dict.get(b"ColorSpace") {
        if let Ok(Object::Name(name)) = doc.get_object(*colorspace_ref) {
            if name.as_slice() == b"ICCBased" {
                if let Ok(Object::Stream(profile_stream)) = doc.get_object(*colorspace_ref) {
                    let icc_path = temp_dir.join(format!("{}.icc", base_name));
                    let _ = fs::write(&icc_path, &profile_stream.content);
                    return Ok(());
                }
            }
        }
    }

    Ok(())
}
