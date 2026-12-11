//! The regex tester (`RegexTesterAction`, `RegexTesterService`), for any pattern field: sample
//! values of the user's own to try a pattern on, and each sample's match and replacement, as
//! PHP's `preg_match()` and `preg_replace()` give them.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use serde::Serialize;

use crate::models::User;
use crate::support::pcre::Pattern;

#[laravel::query]
pub struct Samples {
    context: Option<String>,
}

/// `fetchSamplesForContext()`: up to 50 random values of the user's for a context (none for
/// one it doesn't know).
pub async fn samples(user: Authenticated<User>, Query(query): Query<Samples>) -> laravel::Result<Json<Vec<String>>> {
    let owned = |table: &str| db::table(table).filter(col("user_id").eq(user.id));
    let (builder, column) = match query.context.as_deref().unwrap_or_default() {
        "channels" => (
            owned("channels").filter(col("is_vod").eq(false) & col("title").is_not_null()),
            "title",
        ),
        "vod_channels" => (
            owned("channels").filter(col("is_vod").eq(true) & col("title").is_not_null()),
            "title",
        ),
        "groups" => (owned("groups").filter(col("type").eq("live")), "name"),
        "vod_groups" => (owned("groups").filter(col("type").eq("vod")), "name"),
        "series" => (owned("series").filter(col("name").is_not_null()), "name"),
        "categories" => (owned("categories").filter(col("name").is_not_null()), "name"),
        "epg_channels" => (
            owned("epg_channels").filter(col("display_name").is_not_null()),
            "display_name",
        ),
        "urls" => (owned("channels").filter(col("url").is_not_null()), "url"),
        _ => return Ok(Json(Vec::new())),
    };
    let values: Vec<Option<String>> = builder.order_by(db::random()).limit(50).pluck(column).await?;
    Ok(Json(values.into_iter().flatten().collect()))
}

#[laravel::query]
pub struct Test {
    pattern: Option<String>,
    flags: Option<String>,
    replacement: Option<String>,
    samples: Option<String>,
}

/// One sample's outcome.
#[derive(Serialize)]
pub struct Outcome {
    input: String,
    matches: bool,
    output: String,
}

/// What a test found: the pattern's error, else each sample's outcome.
#[derive(Serialize)]
pub struct Tested {
    error: Option<String>,
    results: Vec<Outcome>,
}

/// `RegexTesterService::test()` on `normalizeSamples()`'s lines.
pub async fn test(Query(query): Query<Test>) -> laravel::Result<Json<Tested>> {
    let pattern = query.pattern.unwrap_or_default();
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Ok(Json(Tested {
            error: None,
            results: Vec::new(),
        }));
    }
    let flags = query.flags.unwrap_or_default();
    let Ok(compiled) = Pattern::from_user_input(pattern, &flags) else {
        // `preg_last_error_msg()` after a pattern that doesn't compile
        return Ok(Json(Tested {
            error: Some("Invalid regex: Internal error".to_owned()),
            results: Vec::new(),
        }));
    };
    let replacement = query.replacement.unwrap_or_default();
    let samples = query.samples.unwrap_or_default();
    let results = samples
        .split('\n')
        .map(|line| line.trim_matches(PHP_TRIM))
        .filter(|line| !line.is_empty())
        .map(|sample| Outcome {
            input: sample.to_owned(),
            matches: compiled.is_match(sample),
            output: compiled
                .replace_all(sample, &replacement)
                .unwrap_or_else(|| sample.to_owned()),
        })
        .collect();
    Ok(Json(Tested { error: None, results }))
}

/// What PHP's `trim()` strips.
const PHP_TRIM: &[char] = &[' ', '\t', '\n', '\r', '\0', '\x0B'];
