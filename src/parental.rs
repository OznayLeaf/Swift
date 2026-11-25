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

/// The switch blocks "Moderate" and above. It began at "Mild", but IMDb's
/// Mild covers ordinary PG-13/TV-14 innuendo (The Flash's sex & nudity is
/// "Mild"), so it hid mainstream titles from search and the shelves — the
/// filter's job is mature content, not a family film.
pub fn blocks(severity: u8) -> bool {
    severity >= MODERATE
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    version: u32,
    /// IMDb id → Sex & Nudity severity.
    #[serde(default)]
    items: HashMap<String, u8>,
    /// IMDb ids whose guide has no Sex & Nudity entry, with when we asked.
    /// Without this an unrated title is re-queried on every launch, and the
    /// round trip to IMDb is about a second even for a single id (measured).
    /// Additive, so a version-1 file still loads.
    #[serde(default)]
    unrated: HashMap<String, i64>,
}

const FILE_NAME: &str = "parental.json";
const VERSION: u32 = 1;
/// A guide can be filled in later, so an empty answer is remembered for three
/// days rather than forever: short enough that a guide published this week is
/// picked up soon, long enough that a launch does not pay for it again.
const UNRATED_TTL: i64 = 3 * 24 * 60 * 60;

fn path() -> Option<PathBuf> {
    crate::storage::dir().map(|dir| dir.join(FILE_NAME))
}

fn levels() -> &'static Mutex<File> {
    static LEVELS: OnceLock<Mutex<File>> = OnceLock::new();
    LEVELS.get_or_init(|| {
        let file = path()
            .and_then(|path| crate::storage::read_json::<File>(&path))
            .unwrap_or_default();
        log::info!(
            "parental guide cache: {} titles rated, {} without a rating",
            file.items.len(),
            file.unrated.len()
        );
        Mutex::new(file)
    })
}

/// The cached severity for an IMDb id, if we have looked it up before.
pub fn cached(imdb_id: &str) -> Option<u8> {
    levels()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .items
        .get(imdb_id)
        .copied()
}

/// True when asking about this id again cannot tell us anything new: it is
/// rated, or IMDb had no rating for it recently enough.
pub fn known(imdb_id: &str) -> bool {
    let file = levels().lock().unwrap_or_else(|poison| poison.into_inner());
    if file.items.contains_key(imdb_id) {
        return true;
    }
    file.unrated
        .get(imdb_id)
        .map(|asked| crate::storage::unix_now() - asked < UNRATED_TTL)
        .unwrap_or(false)
}

fn remember(found: &HashMap<String, u8>, unrated: &[String]) {
    if found.is_empty() && unrated.is_empty() {
        return;
    }
    let now = crate::storage::unix_now();
    let (snapshot, changed) = {
        let mut file = levels().lock().unwrap_or_else(|poison| poison.into_inner());
        let mut changed = false;
        for (id, level) in found {
            if file.items.get(id) != Some(level) {
                file.items.insert(id.clone(), *level);
                changed = true;
            }
            // A title that has a rating is no longer "unrated".
            if file.unrated.remove(id).is_some() {
                changed = true;
            }
        }
        for id in unrated {
            if !file.items.contains_key(id) {
                file.unrated.insert(id.clone(), now);
                changed = true;
            }
        }
        let mut snapshot = file.clone();
        snapshot.version = VERSION;
        (snapshot, changed)
    };
    // A lookup that only repeats what is already cached rewrites nothing.
    if !changed {
        return;
    }
    if let Some(path) = path() {
        if let Err(error) = crate::storage::write_json_atomic(&path, &snapshot) {
            log::warn!("could not write the parental cache: {error}");
        }
    }
}

/// One GraphQL request per batch of IMDb ids. Missing ids are simply absent
/// from the answer, which is exactly what the caller treats as "unknown".
///
/// The batches run together: a page of eighty titles used to pay four request
/// latencies in series, and this is one of the first things a cold start waits
/// for (measured: 5.0 s to rank Discover's first page before this change).
pub async fn lookup(http: &reqwest::Client, ids: &[String]) -> HashMap<String, u8> {
    let mut tasks = tokio::task::JoinSet::new();
    for chunk in ids.chunks(BATCH) {
        let http = http.clone();
        let chunk = chunk.to_vec();
        tasks.spawn(async move { fetch_batch(&http, &chunk).await });
    }

    let mut found: HashMap<String, u8> = HashMap::new();
    let mut unrated: Vec<String> = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(Answer { levels, unrated: none }) => {
                found.extend(levels);
                unrated.extend(none);
            }
            Err(error) => log::warn!("IMDb parental guide task failed: {error}"),
        }
    }
    remember(&found, &unrated);
    found
}

/// One batch's answer: the severities it proved, and the ids whose guide has no
/// Sex & Nudity entry (so they need not be asked about again for a while).
struct Answer {
    levels: HashMap<String, u8>,
    unrated: Vec<String>,
}

/// One batched query for at most `BATCH` ids; an empty answer on any failure, so
/// a single bad batch leaves the titles it covers unknown rather than blocking.
async fn fetch_batch(http: &reqwest::Client, chunk: &[String]) -> Answer {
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
                return Answer::empty();
            }
        },
        Ok(response) => {
            log::warn!("IMDb parental guide returned HTTP {}", response.status());
            return Answer::empty();
        }
        Err(error) => {
            log::warn!("IMDb parental guide failed: {error}");
            return Answer::empty();
        }
    };

    match parse(&body, chunk) {
        Ok(answer) => answer,
        Err(error) => {
            log::warn!("could not parse the IMDb parental guide: {error}");
            Answer::empty()
        }
    }
}

impl Answer {
    fn empty() -> Self {
        Self {
            levels: HashMap::new(),
            unrated: Vec::new(),
        }
    }
}

/// The `Sex & Nudity` severity out of one batched answer. Aliases are matched
/// back to ids by position, so a missing title never shifts the rest.
///
/// A title IMDb answered without a Sex & Nudity rating is reported as unrated,
/// whether its guide is empty or missing entirely: asking again in a few days
/// is enough, and until then the title is kept, which is what an unanswered
/// title was already treated as.
fn parse(body: &str, ids: &[String]) -> Result<Answer, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(body)?;
    let mut answer = Answer::empty();
    let Some(data) = value.get("data").and_then(|data| data.as_object()) else {
        return Ok(answer);
    };
    for (index, id) in ids.iter().enumerate() {
        let categories = data
            .get(&format!("t{index}"))
            .and_then(|title| title.get("parentsGuide"))
            .and_then(|guide| guide.get("categories"))
            .and_then(|categories| categories.as_array());
        let Some(categories) = categories else {
            answer.unrated.push(id.clone());
            continue;
        };
        let mut rated = false;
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
                answer.levels.insert(id.clone(), level);
                rated = true;
            }
        }
        if !rated {
            answer.unrated.push(id.clone());
        }
    }
    Ok(answer)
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
    fn blocks_from_moderate_up() {
        assert!(!blocks(NONE));
        // Mild is ordinary PG-13 innuendo, not mature content.
        assert!(!blocks(MILD));
        assert!(blocks(MODERATE));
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
        let answer = parse(body, &ids).expect("parse");
        assert_eq!(answer.levels.get("tt1"), Some(&MODERATE));
        assert_eq!(answer.levels.get("tt2"), None);
        assert_eq!(answer.levels.get("tt3"), Some(&NONE));
        // tt2 has no guide at all; it is remembered as unrated so the next
        // launch does not ask IMDb about it again, and the two rated ids are
        // obviously not unrated.
        assert_eq!(answer.unrated, vec!["tt2".to_string()]);
    }

    #[test]
    fn a_guide_without_a_sex_rating_is_remembered_as_unrated() {
        let body = r#"{"data":{"t0":{"parentsGuide":{"categories":[
            {"category":{"id":"VIOLENCE"},"severity":{"text":"Mild"}}]}}}}"#;
        let ids = vec!["tt9".to_string()];
        let answer = parse(body, &ids).expect("parse");
        assert!(answer.levels.is_empty());
        assert_eq!(answer.unrated, vec!["tt9".to_string()]);
    }
}
