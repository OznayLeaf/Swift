//! Poster and backdrop loading (architecture.md §12).
//!
//! Everything heavy happens off the UI thread: the bytes are fetched (or read
//! from the disk cache), decoded and downscaled to the display size, and only
//! the finished RGBA buffer crosses back to the event loop, which turns it into
//! a `slint::Image`. A small map of decoded buffers keeps a page instant when it
//! is opened again; the Slint models share those buffers rather than copying.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use image::imageops::FilterType;
use tokio::sync::Semaphore;

use crate::tmdb::cache::DiskCache;

/// Decoded images kept in memory, so going back to a page is instant instead
/// of a disk read and a decode per card. Roughly 30 MB at the poster size.
const MEMORY_ENTRIES: usize = 64;
/// Decodes in flight at once. Higher just queues on the CPU and makes the grid
/// arrive in clumps; this keeps it arriving continuously.
const MAX_IN_FLIGHT: usize = 6;
/// Cached image files kept on disk. Browsing every page of Discover touches a
/// few hundred posters; this keeps that history and drops what has aged out.
const CACHE_FILES: usize = 600;

/// One separable box-blur pass over `src`, clamping at the edges.
fn box_pass(
    src: &[[f32; 3]],
    width: u32,
    height: u32,
    radius: i32,
    horizontal: bool,
) -> Vec<[f32; 3]> {
    let mut dst = vec![[0.0f32; 3]; src.len()];
    let span = (radius * 2 + 1) as f32;
    let max_x = width as i32 - 1;
    let max_y = height as i32 - 1;
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            let mut sum = [0.0f32; 3];
            for step in -radius..=radius {
                let (sx, sy) = if horizontal { (x + step, y) } else { (x, y + step) };
                let index = (sy.clamp(0, max_y) as u32 * width + sx.clamp(0, max_x) as u32) as usize;
                let pixel = src[index];
                sum[0] += pixel[0];
                sum[1] += pixel[1];
                sum[2] += pixel[2];
            }
            dst[(y as u32 * width + x as u32) as usize] = [
                sum[0] / span,
                sum[1] / span,
                sum[2] / span,
            ];
        }
    }
    dst
}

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
    /// Decoded images plus the order they were inserted, so a full cache
    /// evicts the single oldest entry instead of wiping everything (which is
    /// what made scrolling a long row re-decode the same posters).
    memory: Mutex<(HashMap<String, Arc<Decoded>>, VecDeque<String>)>,
    permits: Semaphore,
    /// One gate per URL currently being fetched, so concurrent callers share
    /// the work instead of each downloading and decoding the same image.
    inflight: Mutex<HashMap<String, Arc<Semaphore>>>,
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
            crate::storage::prune_dir(dir, CACHE_FILES);
        }
        Self {
            http,
            dir,
            memory: Mutex::new((HashMap::new(), VecDeque::new())),
            permits: Semaphore::new(MAX_IN_FLIGHT),
            inflight: Mutex::new(HashMap::new()),
        }
    }

    fn memory_key(url: &str, target_width: u32) -> String {
        format!("{target_width}:{url}")
    }

    fn memory(&self, key: &str) -> Option<Arc<Decoded>> {
        let Ok(mut memory) = self.memory.lock() else {
            return None;
        };
        let value = memory.0.get(key).cloned();
        // Touch recency on a hit so the oldest *unused* entry is evicted, not
        // the oldest inserted one: a poster scrolled past and back stays cheap.
        if value.is_some() {
            if let Some(position) = memory.1.iter().position(|entry| entry.as_str() == key) {
                let entry = memory.1.remove(position).unwrap();
                memory.1.push_back(entry);
            }
        }
        value
    }

    fn remember(&self, key: String, decoded: Arc<Decoded>) {
        let Ok(mut memory) = self.memory.lock() else {
            return;
        };
        if memory.0.contains_key(&key) {
            memory.0.insert(key.clone(), decoded);
            if let Some(position) = memory.1.iter().position(|entry| entry.as_str() == key) {
                memory.1.remove(position);
            }
            memory.1.push_back(key.clone());
            return;
        }
        if memory.0.len() >= MEMORY_ENTRIES {
            // Evict the single oldest entry instead of clearing the whole
            // cache, so a long scroll never re-decodes every poster.
            if let Some(oldest) = memory.1.pop_front() {
                memory.0.remove(&oldest);
            }
        }
        memory.1.push_back(key.clone());
        memory.0.insert(key, decoded);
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
            // A temp name no other write shares, so two loads of the same poster
            // cannot half-overwrite each other's file.
            let temp = crate::storage::temp_path(&path);
            if tokio::fs::write(&temp, &bytes).await.is_ok() {
                if let Err(error) = tokio::fs::rename(&temp, &path).await {
                    log::debug!("could not commit {}: {error}", path.display());
                }
            }
        }
        Ok(bytes)
    }

    /// Fetches, decodes and downscales an image to `target_width` pixels wide.
    ///
    /// An image already decoded at this width is answered from memory, which is
    /// what makes returning to a page instant.
    pub async fn load(&self, url: &str, target_width: u32) -> Result<Arc<Decoded>, Error> {
        let key = Self::memory_key(url, target_width);
        if let Some(hit) = self.memory(&key) {
            return Ok(hit);
        }

        // Single flight per URL: Home's shelves and Discover's first page are
        // ranked from the same pools, so they ask for the same posters at the
        // same moment. One task fetches and decodes, the rest wait on this
        // gate and then read the memory cache.
        let gate = self
            .inflight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone();
        let permit = match gate.acquire().await {
            Ok(permit) => permit,
            Err(_) => return Err(Error::Io(std::io::Error::other("in-flight gate closed"))),
        };
        // Somebody else may have finished this image while we waited.
        let result = match self.memory(&key) {
            Some(hit) => Ok(hit),
            None => self.decode(url, target_width, key.clone()).await,
        };
        drop(permit);
        self.release(&key);
        result
    }

    /// Fetches, decodes and remembers one image. The caller holds its gate.
    async fn decode(
        &self,
        url: &str,
        target_width: u32,
        key: String,
    ) -> Result<Arc<Decoded>, Error> {
        let _permit = self.permits.acquire().await;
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
        let decoded = Arc::new(decoded);
        self.remember(key, decoded.clone());
        Ok(decoded)
    }

    /// Drops an in-flight gate once no other task is queued on it. The map and
    /// this call each hold one reference; anything above that is a waiter.
    fn release(&self, key: &str) {
        let mut inflight = self
            .inflight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(gate) = inflight.get(key) {
            if Arc::strong_count(gate) <= 2 {
                inflight.remove(key);
            }
        }
    }
}

impl Decoded {
    /// A blurred copy for use as a full-screen backdrop.
    ///
    /// The cheapest blur that still reads as one: the pixels are averaged down
    /// to `width` columns first (so a 1280px backdrop lands as ~100x56), then
    /// two separable box passes soften it. That is a few thousand pixels per
    /// frame-of-work, not millions, so it can even run on the UI thread.
    pub fn blurred(&self, width: u32) -> Decoded {
        let width = width.clamp(2, self.width.max(2));
        let height = ((self.height as f32) * (width as f32) / (self.width.max(1) as f32))
            .round()
            .max(2.0) as u32;

        let mut pixels: Vec<[f32; 3]> = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            let y0 = y as u64 * self.height as u64 / height as u64;
            let y1 = (((y as u64 + 1) * self.height as u64 / height as u64).max(y0 + 1))
                .min(self.height as u64);
            for x in 0..width {
                let x0 = x as u64 * self.width as u64 / width as u64;
                let x1 = (((x as u64 + 1) * self.width as u64 / width as u64).max(x0 + 1))
                    .min(self.width as u64);
                let (mut r, mut g, mut b, mut count) = (0u32, 0u32, 0u32, 0u32);
                for sy in y0..y1 {
                    let row = sy as u32 * self.width;
                    for sx in x0..x1 {
                        let i = ((row + sx as u32) * 4) as usize;
                        r += self.rgba[i] as u32;
                        g += self.rgba[i + 1] as u32;
                        b += self.rgba[i + 2] as u32;
                        count += 1;
                    }
                }
                let count = count.max(1) as f32;
                pixels.push([r as f32 / count, g as f32 / count, b as f32 / count]);
            }
        }

        for _ in 0..2 {
            pixels = box_pass(&pixels, width, height, 2, true);
            pixels = box_pass(&pixels, width, height, 2, false);
        }

        // A quarter more saturation than the artwork has. Blurring averages
        // colours into a grey wash and the scrim on top mutes it further, so
        // the backdrop needs a nudge to still read as the poster's palette.
        for pixel in pixels.iter_mut() {
            let luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            for channel in pixel.iter_mut() {
                *channel = (luma + (*channel - luma) * 1.25).clamp(0.0, 255.0);
            }
        }

        let rgba = pixels
            .iter()
            .flat_map(|pixel| [pixel[0] as u8, pixel[1] as u8, pixel[2] as u8, 255])
            .collect();
        Decoded {
            width,
            height,
            rgba,
        }
    }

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
