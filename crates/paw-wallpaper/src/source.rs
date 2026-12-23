//! A wallpaper file, opened.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use image::DynamicImage;

use crate::heif::{self, Heif};
use crate::metadata::{self, Dynamic};

/// A wallpaper file: what it is and what it says, but no pixels yet. Its
/// functions read the disk and take their time: not for the UI thread.
#[derive(Debug)]
pub struct Source {
    path: PathBuf,
    /// None: an ordinary picture.
    heif: Option<Heif>,
    dynamic: Option<Dynamic>,
}

impl Source {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        guarded(|| {
            // Unlike the contents, an extension can be wrong or missing.
            let heif = heif::is_heif_file(path)
                .then(|| Heif::open(path))
                .transpose()?;
            let dynamic = heif.as_ref().and_then(|heif| {
                heif.xmp()
                    .iter()
                    .find_map(|xmp| metadata::read(xmp, heif.count(), heif.primary()))
            });
            if let (Some(heif), Some(dynamic)) = (&heif, &dynamic) {
                log::info!(
                    "dynamic wallpaper {}: {} pictures, {:?}",
                    path.display(),
                    heif.count(),
                    dynamic.modes()
                );
            }
            Ok(Self {
                path: path.to_path_buf(),
                heif,
                dynamic,
            })
        })
    }

    /// What makes it dynamic, if it is.
    pub fn dynamic(&self) -> Option<&Dynamic> {
        self.dynamic.as_ref()
    }

    /// The picture to show when nothing says which, or the right one cannot
    /// be read.
    pub fn primary(&self) -> usize {
        self.heif.as_ref().map_or(0, Heif::primary)
    }

    /// Decodes one picture, at its full size.
    pub fn decode(&self, picture: usize) -> anyhow::Result<DynamicImage> {
        guarded(|| match &self.heif {
            Some(heif) => heif.decode(picture).map(DynamicImage::ImageRgba8),
            None => Ok(image::ImageReader::open(&self.path)?
                .with_guessed_format()?
                .decode()?),
        })
    }
}

/// Files come from anywhere: a decoder that panics over one must not take
/// the shell with it.
fn guarded<T>(work: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("the decoder panicked")))
}
