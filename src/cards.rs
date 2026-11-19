//! Turning a `Title` into the card model both pages draw.

use slint::{Image, Model, ModelRc, SharedString, VecModel};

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

/// Applies `edit` to every card in one row that matches. TMDb ids are only
/// unique per kind, so an artwork patch passes the kind and a mark does not.
/// Every card model on screen is a `VecModel<Poster>`, which is what makes a
/// patch in place possible at all.
pub fn edit_cards(items: &ModelRc<Poster>, id: i32, kind: Option<i32>, edit: impl Fn(&mut Poster)) {
    let Some(model) = items.as_any().downcast_ref::<VecModel<Poster>>() else {
        return;
    };
    for index in 0..model.row_count() {
        let Some(mut poster) = model.row_data(index) else {
            continue;
        };
        if poster.id != id || kind.is_some_and(|kind| poster.kind != kind) {
            continue;
        }
        edit(&mut poster);
        model.set_row_data(index, poster);
    }
}

/// Re-reads the watched store onto one row, so a finished title grows its eye
/// without the page reloading.
pub fn sync_watched(items: &ModelRc<Poster>) {
    let store = crate::storage::watched::store();
    let Some(model) = items.as_any().downcast_ref::<VecModel<Poster>>() else {
        return;
    };
    for index in 0..model.row_count() {
        let Some(mut poster) = model.row_data(index) else {
            continue;
        };
        let watched = store.has_title(poster.id.max(0) as u64, MediaKind::from_code(poster.kind));
        if poster.watched != watched {
            poster.watched = watched;
            model.set_row_data(index, poster);
        }
    }
}
