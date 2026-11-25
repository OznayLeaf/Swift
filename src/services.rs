//! Process-wide networking services: one TMDb client and one image loader,
//! shared by the catalog, the detail screen and Watch Later.

use std::sync::{Arc, OnceLock};

use crate::images::Loader;
use crate::tmdb::{Client, DEFAULT_TMDB_TOKEN};

static CLIENT: OnceLock<Arc<Client>> = OnceLock::new();
static LOADER: OnceLock<Arc<Loader>> = OnceLock::new();

pub fn init() {
    if CLIENT.get().is_some() {
        return;
    }
    // Retrying a few times costs nothing (Client::new only builds the HTTP
    // client) and keeps the app from starting with no catalog because of a
    // transient TLS or filesystem hiccup.
    for attempt in 1..=3 {
        match Client::new(
            DEFAULT_TMDB_TOKEN.to_string(),
            crate::paths::catalog_cache(),
        ) {
            Ok(client) => {
                let loader = Arc::new(Loader::new(
                    client.http().clone(),
                    crate::paths::image_cache(),
                ));
                let _ = CLIENT.set(Arc::new(client));
                let _ = LOADER.set(loader);
                return;
            }
            Err(error) => {
                log::warn!("could not build the TMDb client (attempt {attempt}/3): {error}");
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }
    log::error!("TMDb client unavailable after retries; catalog will not load");
}

pub fn client() -> Option<Arc<Client>> {
    CLIENT.get().cloned()
}

pub fn loader() -> Option<Arc<Loader>> {
    LOADER.get().cloned()
}
