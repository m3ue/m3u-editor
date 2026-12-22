//! `CopilotDocsSearch`: the documentation index the docs site publishes
//! (`/data/copilot-docs-1.x.json`, built from the docs on every deploy), ranked against a question,
//! so the Copilot cites pages that exist. The docs site is versioned: `/data/copilot-docs.json` is
//! the 0.x (PHP) docs' index, which those installs still fetch.

use std::collections::BTreeMap;

use laravel::http::client;
use laravel::prelude::*;
use serde_json::Value;

/// `config('dev.docs_url')`.
pub const DOCS_URL: &str = "https://m3ue.sparkison.dev";

const FRESH_CACHE_KEY: &str = "copilot-docs-index-1.x";
const STALE_CACHE_KEY: &str = "copilot-docs-index-1.x-stale";

const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "was", "were", "be", "been", "has", "have", "had", "do", "does", "did", "will",
    "would", "could", "should", "can", "may", "how", "what", "where", "when", "why", "which", "who", "to", "in", "on",
    "at", "for", "of", "with", "about", "and", "or", "it", "its", "this", "that", "there", "i", "me", "my", "we",
    "you", "your", "get", "set", "use", "using", "make", "work", "works",
];

/// A ranked section of the docs.
#[derive(Debug, Clone, PartialEq)]
pub struct Result {
    pub page: String,
    pub url: String,
    pub heading: String,
    pub text: String,
    pub score: f64,
}

fn index_url() -> String {
    format!("{DOCS_URL}/data/copilot-docs-1.x.json")
}

/// `loadIndex()`: the published index, cached for six hours, or the last good copy (kept a month)
/// while the docs site can't be reached.
pub async fn load_index() -> laravel::Result<Option<Value>> {
    if let Some(fresh) = laravel::cache::get::<Value>(FRESH_CACHE_KEY).await? {
        return Ok(Some(fresh));
    }
    let fetched = match client::get(index_url()).timeout(8.seconds()).accept_json().await {
        Ok(response) if response.successful() => response.json::<Value>().ok(),
        _ => None,
    };
    if let Some(index) = fetched.filter(|index| index["pages"].is_array()) {
        laravel::cache::put(FRESH_CACHE_KEY, index.clone(), 6.hours()).await?;
        laravel::cache::put(STALE_CACHE_KEY, index.clone(), 30.days()).await?;
        return Ok(Some(index));
    }
    laravel::cache::get::<Value>(STALE_CACHE_KEY).await
}

/// `search()`: the sections that best match `query`, best first (BM25 over each section's body,
/// with a boost for its heading and its page's title, description, tags and path).
pub fn search(index: &Value, query: &str, limit: usize) -> Vec<Result> {
    let terms = terms(query);
    if terms.is_empty() {
        return Vec::new();
    }
    struct Entry<'a> {
        page: &'a Value,
        section: &'a Value,
        meta: BTreeMap<String, usize>,
        heading: BTreeMap<String, usize>,
        body: BTreeMap<String, usize>,
    }
    let mut entries = Vec::new();
    let mut frequency: BTreeMap<&str, usize> = terms.iter().map(|term| (term.as_str(), 0)).collect();
    for page in index["pages"].as_array().into_iter().flatten() {
        let tags = page["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        let meta = tokenize(
            &[
                page["title"].as_str().unwrap_or_default(),
                page["description"].as_str().unwrap_or_default(),
                &tags,
                &page["path"].as_str().unwrap_or_default().replace(['/', '_', '-'], " "),
            ]
            .join(" "),
        );
        for section in page["sections"].as_array().into_iter().flatten() {
            let heading = tokenize(section["heading"].as_str().unwrap_or_default());
            let body = tokenize(section["text"].as_str().unwrap_or_default());
            for term in &terms {
                if meta.contains_key(term) || heading.contains_key(term) || body.contains_key(term) {
                    *frequency.entry(term.as_str()).or_default() += 1;
                }
            }
            entries.push(Entry {
                page,
                section,
                meta: meta.clone(),
                heading,
                body,
            });
        }
    }
    let sections = entries.len().max(1) as f64;
    let mut scored: Vec<Result> = entries
        .iter()
        .filter_map(|entry| {
            let length = entry.body.values().sum::<usize>().max(1) as f64;
            let score: f64 = terms
                .iter()
                .map(|term| {
                    let found = frequency[term.as_str()] as f64;
                    let inverse = (1.0 + (sections - found + 0.5) / (found + 0.5)).ln();
                    let count = entry.body.get(term).copied().unwrap_or_default() as f64;
                    let body = if count > 0.0 {
                        (count * 2.2) / (count + 1.2 * (0.25 + 0.75 * length / 150.0))
                    } else {
                        0.0
                    };
                    let boost = if entry.heading.contains_key(term) { 3.0 } else { 0.0 }
                        + if entry.meta.contains_key(term) { 2.0 } else { 0.0 };
                    inverse * (body + boost)
                })
                .sum();
            (score > 0.0).then(|| {
                let anchor = entry.section["anchor"].as_str().unwrap_or_default();
                let url = entry.page["url"].as_str().unwrap_or_default();
                Result {
                    page: entry.page["title"].as_str().unwrap_or_default().to_owned(),
                    url: if anchor.is_empty() {
                        url.to_owned()
                    } else {
                        format!("{url}#{anchor}")
                    },
                    heading: entry.section["heading"].as_str().unwrap_or_default().to_owned(),
                    text: entry.section["text"].as_str().unwrap_or_default().to_owned(),
                    score,
                }
            })
        })
        .collect();
    scored.sort_by(|left, right| right.score.total_cmp(&left.score));
    scored.truncate(limit);
    scored
}

fn terms(query: &str) -> Vec<String> {
    tokenize(query)
        .into_keys()
        .filter(|word| word.len() > 1 && !STOP_WORDS.contains(&word.as_str()))
        .collect()
}

/// Lowercased word counts, a plural "s" stripped so "playlists" matches "playlist".
fn tokenize(text: &str) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for word in text
        .to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
    {
        if word.is_empty() {
            continue;
        }
        let word = if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
            &word[..word.len() - 1]
        } else {
            word
        };
        *counts.entry(word.to_owned()).or_default() += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ranks_the_section_that_names_the_terms() {
        let index = json!({"pages": [
            {"title": "Playlist Aliases", "url": "https://docs/alias", "sections": [
                {"heading": "Playlist Aliases", "text": "An alias serves an existing playlist under a second identity."},
                {"heading": "Channel filter", "anchor": "channel-filter", "text": "Limit which groups the alias exposes."},
            ]},
            {"title": "EPGs", "url": "https://docs/epg", "sections": [
                {"heading": "Mapping", "text": "Map guide data to channels."},
            ]},
        ]});
        let results = search(&index, "How do I filter alias groups?", 4);
        assert_eq!(results[0].url, "https://docs/alias#channel-filter");
        assert!(results.iter().all(|result| result.page == "Playlist Aliases"));
    }
}
