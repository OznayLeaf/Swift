//! Poster and backdrop loading (architecture.md §12).
//!
//! Everything heavy happens off the UI thread: the bytes are fetched (or read
//! from the disk cache), decoded and downscaled to the display size, and only
//! the finished RGBA buffer crosses back to the event loop, which turns it into
//! a `slint::Image`. No decoded pixels are cached in Rust — the Slint models own
//! the images once they exist, so a second cache would only double memory.

use std::path::PathBuf;

use image::imageops::FilterType;

use crate::tmdb::cache::DiskCache;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("image host returned HTTP {0}")]
    Status(u16),
    #[error("could not decode the image: {0}")]
    Decode(#[from] image::ImageError),
    #[error("could not cache the image: {0}")]
    Io(#[from] std::io::Error),
}

pub struct Loader {
    http: reqwest::Client,
    dir: Option<PathBuf>,
}

/// Decoded, downscaled pixels ready for `slint::Image::from_rgba8`.
#[derive(Debug)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Loader {
    pub fn new(http: reqwest::Client, dir: Option<PathBuf>) -> Self {
        if let Some(dir) = dir.as_ref() {
            if let Err(error) = std::fs::create_dir_all(dir) {
                log::warn!("could not create the image cache at {}: {error}", dir.display());
            }
        }
        Self { http, dir }
    }

    fn path_for(&self, url: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.img", DiskCache::key(url))))
    }

    async fn bytes(&self, url: &str) -> Result<Vec<u8>, Error> {
        if let Some(path) = self.path_for(url) {
            if let Ok(bytes) = tokio::fs::read(&path).await {
                if !bytes.is_empty() {
                    return Ok(bytes);
                }
            }
        }

        let response = self.http.get(url).send().await?;
        if !response.status().is_success() {
            return Err(Error::Status(response.status().as_u16()));
        }
        let bytes = response.bytes().await?.to_vec();

        if let Some(path) = self.path_for(url) {
            let temp = path.with_extension("img.tmp");
            if tokio::fs::write(&temp, &bytes).await.is_ok() {
                if let Err(error) = tokio::fs::rename(&temp, &path).await {
                    log::debug!("could not commit {}: {error}", path.display());
                }
            }
        }
        Ok(bytes)
    }

    /// Fetches, decodes and downscales an image to `target_width` pixels wide.
    pub async fn load(&self, url: &str, target_width: u32) -> Result<Decoded, Error> {
        let bytes = self.bytes(url).await?;
        let decoded = tokio::task::spawn_blocking(move || -> Result<Decoded, Error> {
            let image = image::load_from_memory(&bytes)?;
            let (width, height) = (image.width(), image.height());
            // Never upscale: a small poster stays sharp instead of getting blurry.
            let image = if width > target_width {
                let scaled_height =
                    ((height as f32) * (target_width as f32) / (width as f32)).round() as u32;
                image.resize_exact(target_width, scaled_height.max(1), FilterType::Triangle)
            } else {
                image
            };
            let rgba = image.to_rgba8();
            Ok(Decoded {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            })
        })
        .await
        .map_err(|error| {
            log::error!("image worker failed: {error}");
            Error::Io(std::io::Error::other("image worker panicked"))
        })??;
        Ok(decoded)
    }
}

impl Decoded {
    /// Builds the Slint image. Must run on the UI thread.
    pub fn to_slint_image(&self) -> slint::Image {
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        );
        slint::Image::from_rgba8(buffer)
    }
}
