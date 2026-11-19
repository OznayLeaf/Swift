//! IMDb's parental guide: the real "how sexual is this" rating.
//!
//! TMDb publishes no content descriptors, and keyword tags are a poor stand-in
//! for them — a title with no tags slips through and a violent film with one
//! loose tag does not. IMDb's parents guide does carry a per-category severity
//! for `Sex & Nudity`, so that is what the mature switch reads.
//!
//! Reading it needs two hops: TMDb knows the TMDb id, never the IMDb one, and
//! the IMDb page itself is bot-blocked (HTTP 202, empty body). The GraphQL
//! endpoint the IMDb web client uses answers normally, and it accepts a whole
//! page of titles in one request through field aliases. Those two facts are why
//! this module exists in the shape it does: one `external_ids` lookup per title
//! (cached on disk for a month) and one batched parents-guide query.
//!
//! Unknown is not blocked: a title IMDb has no entry for, or one whose guide
//! has no `Sex & Nudity` category, stays visible.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// The endpoint the IMDb web client itself posts to. No key, no token.
pub const ENDPOINT: &str = "https://api.graphql.imdb.com/";

pub const NONE: u8 = 0;
pub const MILD: u8 = 1;
pub const MODERATE: u8 = 2;
pub const SEVERE: u8 = 3;

/// Titles in one query. IMDb truncates huge documents, and a page of results is
/// twenty titles, so this is more than a page needs.
const BATCH: usize = 24;

/// The switch blocks at "Mild" and above, as asked: "if it's mild or higher,
/// block it".
pub fn blocks(severity: u8) -> bool {
    severity >= MILD
}

/// IMDb's five words, as a rank.
pub fn severity_of(text: &str) -> Option<u8> {
    match text.trim().to_ascii_lowercase().as_str() {
        "none" => Some(NONE),
        "mild" => Some(MILD),
        "moderate" => Some(MODERATE),
        "severe" => Some(SEVERE),
        _ => None,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    items: HashMap<String, u8>,
}

const FILE_NAME: &str = "parental.json";
const VERSION: u32 = 1;

fn path() -> Option<PathBuf> {
    crate::storage::dir().map(|dir| dir.join(FILE_NAME))
}

fn levels() -> &'static Mutex<HashMap<String, u8>> {
    static LEVELS: OnceLock<Mutex<HashMap<String, u8>>> = OnceLock::new();
    LEVELS.get_or_init(|| {
        let items = path()
            .and_then(|path| crate::storage::read_json::<File>(&path))
            .map(|file| file.items)
            .unwrap_or_default();
        log::info!("parental guide cache: {} titles rated", items.len());
        Mutex::new(items)
    })
}

/// The cached severity for an IMDb id, if we have looked it up before.
pub fn cached(imdb_id: &str) -> Option<u8> {
    levels()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(imdb_id)
        .copied()
}

fn remember(found: &HashMap<String, u8>) {
    if found.is_empty() {
        return;
    }
    let (snapshot, changed) = {
        let mut levels = levels().lock().unwrap_or_else(|poison| poison.into_inner());
        let mut changed = false;
        for (id, level) in found {
            if levels.get(id) != Some(level) {
                levels.insert(id.clone(), *level);
                changed = true;
            }
        }
        (levels.clone(), changed)
    };
    // A lookup that only repeats what is already cached rewrites nothing.
    if !changed {
        return;
    }
    if let Some(path) = path() {
        let file = File {
            version: VERSION,
            items: snapshot,
        };
        if let Err(error) = crate::storage::write_json_atomic(&path, &file) {
            log::warn!("could not write the parental cache: {error}");
        }
    }
}

/// One GraphQL request per batch of IMDb ids. Missing ids are simply absent
/// from the answer, which is exactly what the caller treats as "unknown".
pub async fn lookup(http: &reqwest::Client, ids: &[String]) -> HashMap<String, u8> {
    let mut found: HashMap<String, u8> = HashMap::new();
    for chunk in ids.chunks(BATCH) {
        let mut query = String::from("query{");
        for (index, id) in chunk.iter().enumerate() {
            let _ = write!(
                query,
                "t{index}: title(id: \"{id}\") {{ parentsGuide {{ categories {{ category {{ id }} severity {{ text }} }} }} }}"
            );
        }
        query.push('}');

        let response = http
            .post(ENDPOINT)
            .header("content-type", "application/json")
            .header("x-imdb-client-name", "imdb-web-next")
            .json(&serde_json::json!({ "query": query }))
            .send()
            .await;

        let body = match response {
            Ok(response) if response.status().is_success() => match response.text().await {
                Ok(body) => body,
                Err(error) => {
                    log::warn!("IMDb parental guide body failed: {error}");
                    continue;
                }
            },
            Ok(response) => {
                log::warn!("IMDb parental guide returned HTTP {}", response.status());
                continue;
            }
            Err(error) => {
                log::warn!("IMDb parental guide failed: {error}");
                continue;
            }
        };

        match parse(&body, chunk) {
            Ok(levels) => found.extend(levels),
            Err(error) => log::warn!("could not parse the IMDb parental guide: {error}"),
        }
    }
    remember(&found);
    found
}

/// The `Sex & Nudity` severity out of one batched answer. Aliases are matched
/// back to ids by position, so a missing title never shifts the rest.
fn parse(body: &str, ids: &[String]) -> Result<HashMap<String, u8>, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(body)?;
    let mut found = HashMap::new();
    let Some(data) = value.get("data").and_then(|data| data.as_object()) else {
        return Ok(found);
    };
    for (index, id) in ids.iter().enumerate() {
        let Some(categories) = data
            .get(&format!("t{index}"))
            .and_then(|title| title.get("parentsGuide"))
            .and_then(|guide| guide.get("categories"))
            .and_then(|categories| categories.as_array())
        else {
            continue;
        };
        for category in categories {
            let key = category
                .get("category")
                .and_then(|category| category.get("id"))
                .and_then(|id| id.as_str())
                .unwrap_or_default();
            if key != "NUDITY" {
                continue;
            }
            let text = category
                .get("severity")
                .and_then(|severity| severity.get("text"))
                .and_then(|text| text.as_str())
                .unwrap_or_default();
            if let Some(level) = severity_of(text) {
                found.insert(id.clone(), level);
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_severity_words() {
        assert_eq!(severity_of("None"), Some(NONE));
        assert_eq!(severity_of(" mild "), Some(MILD));
        assert_eq!(severity_of("Moderate"), Some(MODERATE));
        assert_eq!(severity_of("Severe"), Some(SEVERE));
        assert_eq!(severity_of("unknown"), None);
    }

    #[test]
    fn blocks_from_mild_up() {
        assert!(!blocks(NONE));
        assert!(blocks(MILD));
        assert!(blocks(SEVERE));
    }

    #[test]
    fn parses_the_sex_and_nudity_category() {
        let body = r#"{"data":{
            "t0":{"parentsGuide":{"categories":[
                {"category":{"id":"VIOLENCE"},"severity":{"text":"Severe"}},
                {"category":{"id":"NUDITY"},"severity":{"text":"Moderate"}}]}},
            "t1":{"parentsGuide":null},
            "t2":{"parentsGuide":{"categories":[
                {"category":{"id":"NUDITY"},"severity":{"text":"None"}}]}}
        }}"#;
        let ids = vec![
            "tt1".to_string(),
            "tt2".to_string(),
            "tt3".to_string(),
        ];
        let found = parse(body, &ids).expect("parse");
        assert_eq!(found.get("tt1"), Some(&MODERATE));
        assert_eq!(found.get("tt2"), None);
        assert_eq!(found.get("tt3"), Some(&NONE));
    }
}
