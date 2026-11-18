//! TMDb catalog access (architecture.md §7).
//!
//! The credential is the hardcoded default read token; Settings will override
//! it in Phase 6. Phase 2 needs lists only — details, certifications and
//! genres land with the detail screen.

pub mod cache;
mod client;
pub mod defaults;

pub use cache::DiskCache;
pub use client::{
    image_url, without_sexual, Client, Detail, Episode, Error, ListRequest, Season, API_BASE,
    BACKDROP_SIZE, BACKDROP_TARGET_WIDTH, POSTER_SIZE, POSTER_TARGET_WIDTH,
};
pub use defaults::{DEFAULT_TMDB_TOKEN, DEFAULT_TMDB_V3_KEY};
