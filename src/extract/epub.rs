use crate::compress::Context;
use crate::error::{Error, Result};
use std::fs;
use std::path::Path;

macro_rules! err {
    ($($arg:tt)*) => { Error::Extract(format!($($arg)*)) };
}

pub(super) fn extract_epub_archive(
    epub_path: &Path,
    temp_dir: &Path,
    ctx: &Context,
) -> Result<usize> {
    let mime_to_ext = |mime: &str| -> &str {
        match mime {
            "image/jpeg" => "jpg",
            "image/png" => "png",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            "image/webp" => "webp",
            "image/tiff" | "image/tif" => "tiff",
            _ => "",
        }
    };

    // Extract src attributes from XHTML/HTML content.
    fn extract_src_attrs(content: &str) -> Vec<String> {
        // ASCII lowercasing keeps byte offsets valid for `content`.
        let lower = content.to_ascii_lowercase();
        lower
            .match_indices("src=")
            .filter_map(|(pos, _)| {
                let rest = &content[pos + 4..];
                let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
                let value = &rest[1..];
                value.find(quote).map(|end| value[..end].to_string())
            })
            .collect()
    }

    // Parse an EPUB3 <nav> document to extract image src references in order.
    // Looks for <nav type="page-list"> first, then <nav type="toc">.
    fn extract_nav_images(
        nav_content: &str,
        nav_resource_path: &Path,
        resources: &std::collections::HashMap<String, epub::doc::ResourceItem>,
        mime_to_ext: fn(&str) -> &str,
    ) -> Vec<ImageRef> {
        use scraper::{Html, Selector};

        let html_doc = Html::parse_document(nav_content);

        // Try page-list first, then toc
        let selectors = [
            r#"nav.epub[type="page-list"]"#,
            r#"nav[epub:type="list.page-list"]"#,
            r#"nav[type="page-list"]"#,
            r#"nav.epub[type="toc"]"#,
            r#"nav[epub:type="nav"]"#,
            r#"nav[type="toc"]"#,
        ];

        let mut nav_sel = None;
        for sel in &selectors {
            if let Ok(s) = Selector::parse(sel) {
                if html_doc.select(&s).next().is_some() {
                    nav_sel = Some(s);
                    break;
                }
            }
        }

        let Some(nav_sel) = nav_sel else {
            return Vec::new();
        };

        let li_sel = Selector::parse("ol > li").unwrap();
        let a_sel = Selector::parse("a").unwrap();
        let img_sel = Selector::parse("img").unwrap();

        let mut images = Vec::new();
        for nav_el in html_doc.select(&nav_sel) {
            for li in nav_el.select(&li_sel) {
                for a in li.select(&a_sel) {
                    if let Some(src) = a.value().attr("href") {
                        // Resolve relative to nav resource
                        let resolved = if let Some(rooted) = src.strip_prefix('/') {
                            rooted.to_string()
                        } else {
                            format!(
                                "{}/{}",
                                nav_resource_path
                                    .parent()
                                    .map(|p| p.to_string_lossy())
                                    .unwrap_or_default(),
                                src
                            )
                        };
                        if let Some(r) = resources.get(&resolved) {
                            let ext = mime_to_ext(&r.mime);
                            if !ext.is_empty() {
                                images.push(ImageRef {
                                    path: r.path.clone(),
                                    ext: ext.to_string(),
                                });
                            }
                        }
                    }
                }
                // Also handle image elements directly inside li
                for img in li.select(&img_sel) {
                    if let Some(src) = img.value().attr("src") {
                        let resolved = if let Some(rooted) = src.strip_prefix('/') {
                            rooted.to_string()
                        } else {
                            format!(
                                "{}/{}",
                                nav_resource_path
                                    .parent()
                                    .map(|p| p.to_string_lossy())
                                    .unwrap_or_default(),
                                src
                            )
                        };
                        if let Some(r) = resources.get(&resolved) {
                            let ext = mime_to_ext(&r.mime);
                            if !ext.is_empty() {
                                images.push(ImageRef {
                                    path: r.path.clone(),
                                    ext: ext.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
        images
    }

    // Extract image paths from NCX TOC NavPoints in order.
    // toc_contents maps NavPoint content paths to their XHTML content for resolving image refs.
    fn extract_toc_images(
        nav_points: &[epub::doc::NavPoint],
        resources: &std::collections::HashMap<String, epub::doc::ResourceItem>,
        toc_contents: &std::collections::HashMap<String, String>,
        spine_resource_paths: &std::collections::HashMap<String, std::path::PathBuf>,
        mime_to_ext: fn(&str) -> &str,
    ) -> Vec<ImageRef> {
        let mut images = Vec::new();
        fn walk_navpoints(
            points: &[epub::doc::NavPoint],
            resources: &std::collections::HashMap<String, epub::doc::ResourceItem>,
            toc_contents: &std::collections::HashMap<String, String>,
            spine_resource_paths: &std::collections::HashMap<String, std::path::PathBuf>,
            mime_to_ext: fn(&str) -> &str,
            images: &mut Vec<ImageRef>,
        ) {
            for point in points {
                // NavPoint.content is a PathBuf pointing to the target file
                if let Some(filename) = point.content.file_name() {
                    let filename_str = filename.to_string_lossy();
                    // Determine extension from filename
                    let ext = if filename_str.ends_with(".jpg") || filename_str.ends_with(".jpeg") {
                        Some("jpg")
                    } else if filename_str.ends_with(".png") {
                        Some("png")
                    } else if filename_str.ends_with(".gif") {
                        Some("gif")
                    } else if filename_str.ends_with(".bmp") {
                        Some("bmp")
                    } else if filename_str.ends_with(".webp") {
                        Some("webp")
                    } else if filename_str.ends_with(".tiff") || filename_str.ends_with(".tif") {
                        Some("tiff")
                    } else {
                        None
                    };

                    if let Some(ext) = ext {
                        // Direct image file — find matching resource by path
                        for r in resources.values() {
                            if r.path == point.content {
                                images.push(ImageRef {
                                    path: r.path.clone(),
                                    ext: ext.to_string(),
                                });
                                break;
                            }
                        }
                    } else {
                        // It's an XHTML file — extract image refs from content
                        // Try pre-fetched content first, then try by path key
                        let content = toc_contents
                            .get(&filename_str.to_string())
                            .or_else(|| {
                                toc_contents.get(&point.content.to_string_lossy().to_string())
                            })
                            .or_else(|| {
                                // Try resolving via spine resource paths
                                spine_resource_paths.iter().find_map(|(_id, path)| {
                                    if path.file_name() == Some(filename) {
                                        toc_contents.get(_id)
                                    } else {
                                        None
                                    }
                                })
                            });

                        if let Some(content_str) = content {
                            let srcs = extract_src_attrs(content_str);
                            for src in srcs {
                                // Try exact match first
                                let found: Option<(std::path::PathBuf, String)> = resources
                                    .get(&src)
                                    .map(|r| (r.path.clone(), r.mime.clone()))
                                    .or_else(|| {
                                        // Resolve relative to any spine resource in same directory
                                        spine_resource_paths.iter().find_map(|(_id, path)| {
                                            let dir = path
                                                .parent()
                                                .map(|p| p.to_string_lossy().to_string());
                                            let resolved = dir.as_ref().map(|dir| {
                                                if let Some(rooted) = src.strip_prefix('/') {
                                                    rooted.to_string()
                                                } else {
                                                    format!("{}/{}", dir, src)
                                                }
                                            });
                                            resolved.and_then(|r| {
                                                resources
                                                    .get(&r)
                                                    .map(|rr| (rr.path.clone(), rr.mime.clone()))
                                            })
                                        })
                                    })
                                    .or_else(|| {
                                        // Fallback: match by basename
                                        if let Some(basename) =
                                            std::path::Path::new(&src).file_name()
                                        {
                                            resources
                                                .values()
                                                .find(|r| {
                                                    r.path
                                                        .file_name()
                                                        .map(|n| n == basename)
                                                        .unwrap_or(false)
                                                })
                                                .map(|r| (r.path.clone(), r.mime.clone()))
                                        } else {
                                            None
                                        }
                                    });
                                if let Some((path, mime)) = found {
                                    let ext = mime_to_ext(&mime);
                                    if !ext.is_empty() {
                                        images.push(ImageRef {
                                            path,
                                            ext: ext.to_string(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                if !point.children.is_empty() {
                    walk_navpoints(
                        &point.children,
                        resources,
                        toc_contents,
                        spine_resource_paths,
                        mime_to_ext,
                        images,
                    );
                }
            }
        }
        walk_navpoints(
            nav_points,
            resources,
            toc_contents,
            spine_resource_paths,
            mime_to_ext,
            &mut images,
        );
        images
    }

    let mut doc = epub::doc::EpubDoc::new(epub_path).map_err(|e| {
        err!(
            "Failed to parse EPUB file: {:?}. Ensure it's a valid EPUB.",
            e
        )
    })?;

    #[derive(Clone)]
    struct ImageRef {
        path: std::path::PathBuf,
        ext: String,
    }

    #[derive(Clone)]
    struct SpineEntry {
        idref: String,
        is_image: bool,
        image_path: Option<std::path::PathBuf>,
        image_ext: Option<String>,
        xhtml_content: Option<String>,
    }

    /// Try to find a resource by resolving a src reference against the spine
    /// item's resource path.
    fn find_resource<'a>(
        src: &str,
        spine_resource_path: &Path,
        resources: &'a std::collections::HashMap<String, epub::doc::ResourceItem>,
    ) -> Option<&'a epub::doc::ResourceItem> {
        // Try exact path match first
        if let Some(r) = resources.get(src) {
            return Some(r);
        }
        // Try resolving relative to spine resource directory
        let base_dir = spine_resource_path
            .parent()
            .map(|p| p.to_string_lossy().to_string());
        if let Some(dir) = base_dir {
            let resolved = if let Some(rooted) = src.strip_prefix('/') {
                rooted.to_string()
            } else {
                format!("{}/{}", dir, src)
            };
            if let Some(r) = resources.get(&resolved) {
                return Some(r);
            }
        }
        // Fallback: match by basename only
        if let Some(basename) = std::path::Path::new(src).file_name() {
            for r in resources.values() {
                if r.path.file_name().map(|n| n == basename).unwrap_or(false) {
                    return Some(r);
                }
            }
        }
        None
    }

    // Phase 1a: Collect spine IDs and image info (immutable phase)
    let mut spine_image_info = Vec::new();
    for item in &doc.spine {
        let idref = &item.idref;
        let is_image;
        let (image_path, image_ext) = if let Some(resource) = doc.resources.get(idref) {
            let ext = mime_to_ext(&resource.mime);
            if !ext.is_empty() {
                is_image = true;
                (Some(resource.path.clone()), Some(ext.to_string()))
            } else {
                is_image = false;
                (None, None)
            }
        } else {
            is_image = false;
            (None, None)
        };
        spine_image_info.push((idref.clone(), is_image, image_path, image_ext));
    }

    // Build spine resource paths map (idref -> resource PathBuf) for NCX TOC resolution
    let spine_resource_paths: std::collections::HashMap<String, std::path::PathBuf> =
        spine_image_info
            .iter()
            .filter_map(|(idref, _, path, _)| path.as_ref().map(|p| (idref.clone(), p.clone())))
            .collect();

    // Pre-fetch NCX TOC XHTML content for image resolution
    // First collect all XHTML filenames from the TOC
    let toc_filenames: Vec<String> = if !doc.toc.is_empty() {
        let mut filenames = Vec::new();
        for point in &doc.toc {
            if let Some(filename) = point.content.file_name() {
                let s = filename.to_string_lossy().to_string();
                if s.ends_with(".xhtml") || s.ends_with(".html") {
                    filenames.push(s);
                }
            }
            for child in &point.children {
                if let Some(filename) = child.content.file_name() {
                    let s = filename.to_string_lossy().to_string();
                    if s.ends_with(".xhtml") || s.ends_with(".html") {
                        filenames.push(s);
                    }
                }
            }
        }
        filenames
    } else {
        Vec::new()
    };

    // Now fetch the content (doc.toc borrow is released)
    let toc_contents: std::collections::HashMap<String, String> = toc_filenames
        .into_iter()
        .filter_map(|filename| {
            doc.get_resource_str(&filename)
                .filter(|(_, mime)| mime.contains("html") || mime.contains("xml"))
                .map(|(content, _)| (filename, content))
        })
        .collect();

    // End immutable phase — `doc.spine` and `doc.resources` borrows released

    // Phase 1b: Fetch XHTML content for non-image spine items
    let entries: Vec<SpineEntry> = spine_image_info
        .into_iter()
        .map(|(idref, is_image, image_path, image_ext)| {
            let xhtml_content = if is_image {
                None
            } else {
                doc.get_resource_str(&idref)
                    .filter(|(_, mime)| mime.contains("html") || mime.contains("xml"))
                    .map(|(content, _)| content)
            };
            SpineEntry {
                idref,
                is_image,
                image_path,
                image_ext,
                xhtml_content,
            }
        })
        .collect();

    // Phase 2: Collect images in reading order (doc is no longer borrowed immutably)
    let mut seen = std::collections::HashSet::new();
    let mut images: Vec<ImageRef> = Vec::new();

    for entry in &entries {
        if entry.is_image {
            if let (Some(path), Some(ext)) = (&entry.image_path, &entry.image_ext) {
                if seen.insert(path.clone()) {
                    images.push(ImageRef {
                        path: path.clone(),
                        ext: ext.clone(),
                    });
                }
            }
            continue;
        }

        // Parse XHTML content for <img src="..."> refs
        if let Some(ref content) = entry.xhtml_content {
            let srcs = extract_src_attrs(content);
            let spine_res_path = doc.resources.get(&entry.idref).map(|r| r.path.clone());
            for src in srcs {
                let resolved_resource = spine_res_path
                    .as_ref()
                    .and_then(|p| find_resource(&src, p, &doc.resources))
                    .or_else(|| find_resource(&src, Path::new(""), &doc.resources));
                if let Some(r) = resolved_resource {
                    let ext = mime_to_ext(&r.mime);
                    if !ext.is_empty() && seen.insert(r.path.clone()) {
                        images.push(ImageRef {
                            path: r.path.clone(),
                            ext: ext.to_string(),
                        });
                    }
                }
            }
        }
    }

    // Fallback: no spine images — try nav document, NCX TOC, then all resources
    if images.is_empty() {
        // 1. Try EPUB3 nav document (page-list or toc)
        let nav_images: Vec<ImageRef> = if let Some(nav_id) = doc.get_nav_id() {
            if let Some((nav_content, nav_mime)) = doc.get_resource_str(&nav_id) {
                if nav_mime.contains("html") || nav_mime.contains("xml") {
                    let nav_res_path = doc
                        .resources
                        .get(&nav_id)
                        .map(|r| r.path.clone())
                        .unwrap_or_default();
                    extract_nav_images(&nav_content, &nav_res_path, &doc.resources, mime_to_ext)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        if !nav_images.is_empty() {
            for img in nav_images {
                if seen.insert(img.path.clone()) {
                    images.push(img);
                }
            }
        }

        // 2. Try NCX TOC (EPUB2)
        if images.is_empty() && !doc.toc.is_empty() {
            let toc_images = extract_toc_images(
                &doc.toc,
                &doc.resources,
                &toc_contents,
                &spine_resource_paths,
                mime_to_ext,
            );
            for img in toc_images {
                if seen.insert(img.path.clone()) {
                    images.push(img);
                }
            }
        }

        // 3. Last resort: all image resources sorted by path
        if images.is_empty() {
            let mut all: Vec<ImageRef> = doc
                .resources
                .values()
                .filter_map(|resource| {
                    let ext = mime_to_ext(&resource.mime);
                    if !ext.is_empty() {
                        Some(ImageRef {
                            path: resource.path.clone(),
                            ext: ext.to_string(),
                        })
                    } else {
                        None
                    }
                })
                .collect();
            all.sort_by(|a, b| a.path.cmp(&b.path));
            for img in all {
                if seen.insert(img.path.clone()) {
                    images.push(img);
                }
            }
        }
    }

    // Now extract images in order
    let mut image_count = 0u32;
    let mut dropped = 0;
    for img in &images {
        ctx.check_cancelled()?;
        image_count += 1;
        let out_name = format!("page_{:04}.{}", image_count, img.ext);
        let out_path = temp_dir.join(&out_name);

        if let Some(data) = doc.get_resource_by_path(&img.path) {
            fs::write(&out_path, data)
                .map_err(|e| err!("Failed to write EPUB image {}: {:?}", out_name, e))?;
        } else {
            dropped += 1;
        }
    }

    Ok(dropped)
}
