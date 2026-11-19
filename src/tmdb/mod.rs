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
    image_url, Client, Detail, Episode, Error, ListRequest, Season, API_BASE, BACKDROP_SIZE,
    BACKDROP_TARGET_WIDTH, POSTER_SIZE, POSTER_TARGET_WIDTH,
};
pub use defaults::{DEFAULT_TMDB_TOKEN, DEFAULT_TMDB_V3_KEY};

/// Today's date as `YYYY-MM-DD` (UTC). Every list compares TMDb's ISO dates
/// against it so nothing unreleased reaches a page.
pub fn today() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| (elapsed.as_secs() / 86_400) as i64)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant's `civil_from_days`: a day count since 1970-01-01 to a
/// calendar date, so the app needs no date crate.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::civil_from_days;

    #[test]
    fn converts_day_counts_to_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
    }
}
