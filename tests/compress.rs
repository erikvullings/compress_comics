use compress_comics::{
    compress, find_comic_files, glob_comic_files, CopyNaming, Error, Options, Outcome, OutputMode,
    Progress, Report, Result,
};
use image::{ImageFormat, Rgb, RgbImage};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::{tempdir, TempDir};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

/// Deterministic noise: PNG cannot compress it, so lossy WebP is smaller.
fn noise(x: u32, y: u32) -> Rgb<u8> {
    let hash =
        (x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77)).wrapping_mul(0xC2B2_AE3D);
    let [r, g, b, _] = hash.to_le_bytes();
    Rgb([r, g, b])
}

/// Default options without upscaling the small test pages.
fn base() -> Options {
    Options {
        target_height: 300,
        ..Options::default()
    }
}

fn picture(format: ImageFormat) -> Vec<u8> {
    let image = RgbImage::from_fn(200, 300, noise);
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(fs::File::create(path).unwrap());
    for (name, data) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

/// A minimal stored (uncompressed) RAR4 archive; no `rar` tool is needed.
fn write_rar(path: &Path, name: &str, data: &[u8]) {
    fn block(kind: u8, flags: u16, body: &[u8]) -> Vec<u8> {
        let mut header = vec![kind];
        header.extend(flags.to_le_bytes());
        header.extend((7 + body.len() as u16).to_le_bytes());
        header.extend(body);
        let mut out = (crc32(&header) as u16).to_le_bytes().to_vec();
        out.extend(header);
        out
    }
    let size = (data.len() as u32).to_le_bytes();
    let mut file = Vec::new();
    file.extend(size); // packed size
    file.extend(size); // unpacked size
    file.push(3); // host OS: Unix
    file.extend(crc32(data).to_le_bytes());
    file.extend(0x5821_0000u32.to_le_bytes()); // DOS time
    file.push(20); // version needed
    file.push(0x30); // stored
    file.extend((name.len() as u16).to_le_bytes());
    file.extend(0o100644u32.to_le_bytes()); // attributes
    file.extend(name.as_bytes());

    let mut archive = b"Rar!\x1a\x07\x00".to_vec();
    archive.extend(block(0x73, 0, &[0; 6]));
    archive.extend(block(0x74, 0x8000, &file));
    archive.extend(data);
    archive.extend(block(0x7b, 0x4000, &[]));
    fs::write(path, archive).unwrap();
}

fn entry_names(path: &Path) -> Vec<String> {
    let zip = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut names: Vec<String> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
    names.sort();
    names
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn book(name: &str) -> (TempDir, PathBuf) {
    let dir = tempdir().unwrap();
    let path = dir.path().join(name);
    let page = picture(ImageFormat::Png);
    write_zip(&path, &[("art/p1.png", &page), ("art/p2.png", &page)]);
    (dir, path)
}

fn run(path: &Path, options: &Options) -> Result<Report> {
    compress(path, options, |_| {}, &AtomicBool::new(false))
}

fn overwrite(backup: bool) -> Options {
    Options {
        output: OutputMode::Overwrite { backup },
        ..base()
    }
}

#[test]
fn cbz_copy_uses_the_optimized_name() {
    let (dir, input) = book("My Book.cbz");
    let original = fs::read(&input).unwrap();

    let report = run(&input, &base()).unwrap();

    let expected = dir.path().join("My Book optimized_webp_q90.cbr");
    assert_eq!(report.outcome, Outcome::Compressed);
    assert_eq!(report.output_path.as_deref(), Some(expected.as_path()));
    assert_eq!((report.images_processed, report.images_skipped), (2, 0));
    assert_eq!(entry_names(&expected), ["art/p1.webp", "art/p2.webp"]);
    assert_eq!(fs::read(&input).unwrap(), original);
    assert_eq!(file_names(dir.path()).len(), 2, "no temporary files left");
}

#[test]
fn copy_honours_directory_and_naming() {
    let (_dir, input) = book("a.cbz");
    let out = tempdir().unwrap();
    let options = Options {
        quality: 70,
        output: OutputMode::Copy {
            dir: Some(out.path().to_path_buf()),
            naming: CopyNaming::Compressed,
        },
        ..base()
    };

    run(&input, &options).unwrap();

    assert_eq!(file_names(out.path()), ["a compressed_q70.cbr"]);
}

#[test]
fn rar_cbr_input() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("rar.cbr");
    write_rar(&input, "p1.png", &picture(ImageFormat::Png));

    let report = run(&input, &base()).unwrap();

    assert_eq!(entry_names(&report.output_path.unwrap()), ["p1.webp"]);
}

#[test]
fn rar_entries_cannot_escape() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("evil.cbr");
    write_rar(&input, "../escape.png", &picture(ImageFormat::Png));

    let error = run(&input, &base()).unwrap_err();

    assert!(matches!(error, Error::NoImages(_)), "{error}");
    assert!(!dir.path().join("escape.png").exists());
}

#[test]
fn zip_cbr_input() {
    let (_dir, input) = book("zipped.cbr");
    let report = run(&input, &base()).unwrap();
    assert_eq!(report.images_processed, 2);
}

#[test]
fn overwrite_with_backup() {
    let (dir, input) = book("a.cbz");
    let original = fs::read(&input).unwrap();

    run(&input, &overwrite(true)).unwrap();

    assert_eq!(file_names(dir.path()), ["a.cbr", "a_original.cbz"]);
    assert_eq!(
        fs::read(dir.path().join("a_original.cbz")).unwrap(),
        original
    );
}

#[test]
fn overwrite_without_backup() {
    for name in ["a.cbz", "a.cbr", "a.CBR"] {
        let (dir, input) = book(name);
        run(&input, &overwrite(false)).unwrap();
        let expected = if name == "a.cbz" { "a.cbr" } else { name };
        assert_eq!(file_names(dir.path()), [expected]);
        assert_eq!(
            entry_names(&dir.path().join(expected)),
            ["art/p1.webp", "art/p2.webp"]
        );
    }
}

#[test]
fn overwrite_never_destroys_another_file() {
    for (other, backup) in [("a.cbr", false), ("a_original.cbz", true)] {
        let (dir, input) = book("a.cbz");
        fs::write(dir.path().join(other), "precious").unwrap();

        let error = run(&input, &overwrite(backup)).unwrap_err();

        assert!(matches!(error, Error::OutputExists(_)), "{error}");
        assert_eq!(
            fs::read_to_string(dir.path().join(other)).unwrap(),
            "precious"
        );
        assert!(input.exists());
    }
}

#[test]
fn an_archive_without_images_is_left_alone() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("a.cbz");
    write_zip(&input, &[("readme.txt", b"no pictures")]);

    let error = run(&input, &overwrite(false)).unwrap_err();

    assert!(matches!(error, Error::NoImages(_)), "{error}");
    assert_eq!(file_names(dir.path()), ["a.cbz"]);
}

#[test]
fn same_format_and_same_stem_keep_every_page() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("a.cbz");
    let (png, jpg) = (picture(ImageFormat::Png), picture(ImageFormat::Jpeg));
    write_zip(&input, &[("p.png", &png), ("p.jpg", &jpg)]);

    for format in ["png", "jpeg", "webp"] {
        let options = Options {
            format: format.parse().unwrap(),
            quality: 50,
            target_height: 150,
            ..base()
        };
        let report = run(&input, &options).unwrap();
        let names = entry_names(&report.output_path.unwrap());
        assert_eq!(names.len(), 2, "{format}: {names:?}");
    }
}

#[test]
fn split_pages_stay_in_order() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("a.cbz");
    let spread = RgbImage::from_fn(600, 300, noise);
    let mut bytes = Cursor::new(Vec::new());
    spread.write_to(&mut bytes, ImageFormat::Png).unwrap();
    write_zip(&input, &[("p1.png", bytes.get_ref())]);
    let options = Options {
        landscape: compress_comics::Landscape::Split,
        ..base()
    };

    let report = run(&input, &options).unwrap();

    assert_eq!(
        entry_names(&report.output_path.unwrap()),
        ["p1.webp", "p1_s2.webp"]
    );
}

#[test]
fn dry_run_and_cancel_write_nothing() {
    let (dir, input) = book("a.cbz");

    let options = Options {
        dry_run: true,
        ..overwrite(false)
    };
    assert_eq!(run(&input, &options).unwrap().outcome, Outcome::DryRun);

    let cancel = AtomicBool::new(false);
    let result = compress(
        &input,
        &overwrite(false),
        // Cancel once the images are done, just before the archive is written.
        |event| {
            if event == Progress::Percent(80) {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );

    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(file_names(dir.path()), ["a.cbz"]);
}

#[test]
fn skip_compression_converts_the_container() {
    let (_dir, input) = book("a.cbz");
    let options = Options {
        skip_compression: true,
        ..base()
    };

    let report = run(&input, &options).unwrap();

    let output = report.output_path.unwrap();
    let mut zip = ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
    let mut page = Vec::new();
    zip.by_name("art/p1.png")
        .unwrap()
        .read_to_end(&mut page)
        .unwrap();
    assert_eq!(page, picture(ImageFormat::Png));
}

#[test]
fn discovery_by_folder_and_glob() {
    let dir = tempdir().unwrap();
    let nested = dir.path().join("series").join("vol1");
    fs::create_dir_all(&nested).unwrap();
    for path in [
        dir.path().join("series").join("Hero 1.cbz"),
        nested.join("Hero 2.cbr"),
        nested.join("Other.cbz"),
        nested.join("notes.txt"),
    ] {
        fs::write(path, "x").unwrap();
    }
    let names = |files: Vec<compress_comics::ComicFile>| {
        let mut names: Vec<String> = files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let root = PathBuf::from(glob::Pattern::escape(&dir.path().to_string_lossy()));

    assert_eq!(
        names(find_comic_files(dir.path())),
        ["Hero 1.cbz", "Hero 2.cbr", "Other.cbz"]
    );
    let pattern = root.join("**").join("Hero*");
    assert_eq!(
        names(glob_comic_files(&pattern.to_string_lossy()).unwrap()),
        ["Hero 1.cbz", "Hero 2.cbr"]
    );
}

#[test]
fn zero_dimensions_are_rejected() {
    let (_dir, input) = book("a.cbz");
    let options = Options {
        target_height: 0,
        ..overwrite(false)
    };
    assert!(matches!(
        run(&input, &options),
        Err(Error::InvalidDimension)
    ));
}

#[test]
fn oversized_webp_is_kept_as_is_instead_of_panicking() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("a.cbz");
    let mut strip = Cursor::new(Vec::new());
    RgbImage::from_fn(2, 17_000, noise)
        .write_to(&mut strip, ImageFormat::Png)
        .unwrap();
    write_zip(&input, &[("p.png", strip.get_ref())]);
    let options = Options {
        target_height: 17_000,
        ..Options::default()
    };

    let report = run(&input, &options).unwrap();

    assert_eq!((report.images_processed, report.images_skipped), (0, 1));
}

#[cfg(feature = "epub")]
#[test]
fn epub_with_odd_markup() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("a.epub");
    let page = picture(ImageFormat::Png);
    write_zip(
        &input,
        &[
            ("mimetype", b"application/epub+zip"),
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="c.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            (
                "c.opf",
                br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="i"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="i">x</dc:identifier><dc:title>t</dc:title></metadata><manifest><item id="p" href="p.xhtml" media-type="application/xhtml+xml"/><item id="im" href="1.png" media-type="image/png"/></manifest><spine><itemref idref="p"/></spine></package>"#,
            ),
            // Non-ASCII text and an unquoted attribute used to panic.
            (
                "p.xhtml",
                "<html><body>\u{130}<p>src=\u{e9}</p><img SRC='1.png'/></body></html>".as_bytes(),
            ),
            ("1.png", &page),
        ],
    );

    let report = run(&input, &base()).unwrap();

    assert_eq!(
        entry_names(&report.output_path.unwrap()),
        ["page_0001.webp"]
    );
}
