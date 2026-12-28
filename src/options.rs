use std::path::PathBuf;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Webp,
    Png,
    Jpeg,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

impl FromStr for OutputFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "webp" => Ok(Self::Webp),
            "png" => Ok(Self::Png),
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            _ => Err(format!("Invalid format: {s}. Supported: webp, png, jpeg")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageResizeMode {
    #[default]
    Height,
    Width,
    Largest,
    Smallest,
}

impl FromStr for ImageResizeMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "height" => Ok(Self::Height),
            "width" => Ok(Self::Width),
            "largest" => Ok(Self::Largest),
            "smallest" => Ok(Self::Smallest),
            _ => Err(format!(
                "Invalid resize mode: {s}. Supported: height, width, largest, smallest"
            )),
        }
    }
}

/// What to do with landscape (two-page) images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Landscape {
    #[default]
    Keep,
    Split,
    Rotate,
}

/// File name of a copy written next to (or instead of) the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CopyNaming {
    /// `<stem> optimized_<format>_q<N>.cbr`
    #[default]
    Optimized,
    /// `<stem> compressed_q<N>.cbr`
    Compressed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputMode {
    /// Leave the input untouched. An earlier copy with the same name is replaced.
    Copy {
        /// Defaults to the input's directory.
        dir: Option<PathBuf>,
        naming: CopyNaming,
    },
    /// Give the result the input's name, with a `.cbr` extension.
    Overwrite {
        /// Keep the input as `<stem>_original.<ext>`.
        backup: bool,
    },
}

impl Default for OutputMode {
    fn default() -> Self {
        Self::Copy {
            dir: None,
            naming: CopyNaming::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// Quality for lossy formats, 1-100.
    pub quality: u8,
    pub target_height: u32,
    /// Width used by the width, largest and smallest resize modes.
    pub max_dimension: u32,
    pub resize_mode: ImageResizeMode,
    pub format: OutputFormat,
    pub landscape: Landscape,
    /// Convert the container only, keeping the images as they are.
    pub skip_compression: bool,
    /// Minimum savings in percent when no image was re-encoded.
    pub min_savings: f64,
    /// Do all the work in a temporary directory but write no output.
    pub dry_run: bool,
    pub output: OutputMode,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            quality: 90,
            target_height: 1800,
            max_dimension: 1200,
            resize_mode: ImageResizeMode::default(),
            format: OutputFormat::default(),
            landscape: Landscape::default(),
            skip_compression: false,
            min_savings: 5.0,
            dry_run: false,
            output: OutputMode::default(),
        }
    }
}
