//! Turning a `Title` into the card model both pages draw.

use slint::{Image, SharedString};

use crate::models::{MediaKind, Title};
use crate::Poster;

/// The chip under a Discover card.
pub fn tag_label(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "Movie",
        MediaKind::Tv => "Show",
    }
}

/// "8.1", or empty when TMDb has no vote yet.
pub fn rating_text(title: &Title) -> String {
    if title.rating > 0.0 {
        format!("{:.1}", title.rating)
    } else {
        String::new()
    }
}

/// Shelf card: title, year · rating and no chip.
pub fn shelf_poster(title: &Title) -> Poster {
    // Any finished film or episode puts the eye on the artwork.
    let watched = crate::storage::watched::store().has_title(title.id, title.kind);
    Poster {
        id: title.id as i32,
        kind: title.kind.code(),
        title: title.name.as_str().into(),
        meta: title.meta_line().into(),
        rating: rating_text(title).into(),
        tag: SharedString::new(),
        watched,
        poster: Image::default(),
    }
}

/// Grid card: the same, plus the Movie/Show chip.
pub fn grid_poster(title: &Title) -> Poster {
    let mut poster = shelf_poster(title);
    poster.tag = tag_label(title.kind).into();
    poster
}
