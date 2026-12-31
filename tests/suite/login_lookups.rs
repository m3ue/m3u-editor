//! What a login's request names (a channel, movie, series, episode or recording) is found among
//! what that login reaches: `Login::channels()`, `movies()`, `series()`, `episodes()` and
//! `recordings()` (`src/xtream/reach.rs`). This reads the login-facing code for a query that
//! finds one by its id alone. What each login then reaches is checked by `access_matrix.rs`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

/// The login-facing code, less `NOT_LOGINS`: a new file there is checked too.
const FOLDERS: [&str; 2] = ["src/xtream", "src/http/handlers"];

/// Files there that no playlist login reaches, and who does.
const NOT_LOGINS: [(&str, &str); 6] = [
    (
        "src/http/handlers/dvr_api.rs",
        "an API token, over its user's own records",
    ),
    (
        "src/http/handlers/dvr_callback.rs",
        "the proxy, about its own recordings",
    ),
    (
        "src/http/handlers/network_playlist.rs",
        "a network's address, over its schedule",
    ),
    (
        "src/http/handlers/sanctum_api.rs",
        "an API token, over its user's own records",
    ),
    ("src/xtream/library.rs", "exports and jobs, over a playlist's own rows"),
    (
        "src/xtream/manual_progress.rs",
        "a signed-in user, over their own records",
    ),
];

/// The functions that find one by its id, and why that's safe. Think twice before adding one: a
/// record a request names comes from the login's own queries.
const BY_ID: [(&str, &str, &str); 14] = [
    // The ids come from the login's own queries
    (
        "src/http/handlers/dispatcharr.rs",
        "profiles",
        "among the login's channels",
    ),
    ("src/xtream/dvr.rs", "find_target", "among the login's recordings"),
    (
        "src/http/handlers/epg_api.rs",
        "load",
        "the channels its guide page listed",
    ),
    (
        "src/http/handlers/epg_api.rs",
        "network_contents",
        "what its network scheduled",
    ),
    ("src/xtream/dvr.rs", "series_rules", "the channels of its own rules"),
    (
        "src/xtream/info.rs",
        "refresh",
        "the row it found, read again after a metadata fetch",
    ),
    ("src/xtream/viewers.rs", "load", "the series of the episodes it reached"),
    // A channel's own catch-up link, followed only to a channel of the same user
    (
        "src/http/handlers/stream.rs",
        "catchup_channel",
        "a linked channel of the same user",
    ),
    (
        "src/xtream/epg.rs",
        "supports_catchup",
        "a linked channel of the same user",
    ),
    // Checked before or after
    (
        "src/http/handlers/dvr_stream.rs",
        "by_id",
        "the DVR API's token found it first",
    ),
    (
        "src/http/handlers/stream.rs",
        "direct",
        "only tells a movie from a channel or an episode",
    ),
    (
        "src/xtream/viewers.rs",
        "is_outside_playlist",
        "whether an id the login can't reach exists",
    ),
    (
        "src/xtream/viewers.rs",
        "channel_tmdb_id",
        "a saved row's movie, checked when it was saved",
    ),
    (
        "src/xtream/viewers.rs",
        "episode",
        "a saved row's episode, checked when it was saved",
    ),
];

/// A query over one of the records, from its table or its model.
static QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        table\(\s*"(?:channels|series|episodes|dvr_recordings)(?:\ as\ \w+)?"\s*\)
        | \b(?:Channel|Series|Episode|DvrRecording|Target)::query\(\)
        | \bStream(?:Channel|Episode)::find\("#,
    )
    .unwrap()
});

/// A record picked by its id: `id.eq(..)`, `id.is_in(..)`, `uuid.eq(..)` or `find(..)`.
static BY_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:col\("(?:\w+\.)?(?:uu)?id"\)|::(?:uu)?id)\s*\.(?:eq|is_in)\(\s*|(?:\.|::)find(?:_or_fail)?\("#)
        .unwrap()
});

static FUNCTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*(?:pub(?:\([\w ]+\))? )?(?:async )?fn (\w+)").unwrap());

/// The functions of a file that find a record by its id alone.
fn lookups(source: &str) -> BTreeSet<String> {
    QUERY
        .find_iter(source)
        .filter(|query| {
            // Up to the end of its statement, or of the function it's the last expression of
            let rest = &source[query.start()..];
            let end = [rest.find(';'), rest.find("\n}")].into_iter().flatten().min();
            let statement = &rest[..end.unwrap_or(rest.len())];
            // An id compared to another column is a join, not a lookup
            BY_KEY
                .find_iter(statement)
                .any(|key| !statement[key.end()..].starts_with("col("))
        })
        .map(|query| {
            let function = FUNCTION.captures_iter(&source[..query.start()]).last();
            function.map_or_else(|| "(none)".to_owned(), |function| function[1].to_owned())
        })
        .collect()
}

#[test]
fn a_login_finds_records_only_among_its_own() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = BTreeSet::new();
    let mut files = BTreeSet::new();
    for folder in FOLDERS {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let file = format!("{folder}/{}", path.file_name().unwrap().to_string_lossy());
            if !NOT_LOGINS.iter().any(|(skipped, _)| *skipped == file) {
                let source = std::fs::read_to_string(&path).unwrap();
                found.extend(lookups(&source).into_iter().map(|function| (file.clone(), function)));
            }
            files.insert(file);
        }
    }

    let allowed: BTreeSet<(String, String)> = BY_ID
        .iter()
        .map(|(file, function, _)| ((*file).to_owned(), (*function).to_owned()))
        .collect();
    let unexplained: Vec<_> = found.difference(&allowed).collect();
    assert!(
        unexplained.is_empty(),
        "these find a record by its id alone. Find it through the login (`login.channels()` and \
         the others in src/xtream/reach.rs), or add it to BY_ID with why it's safe: {unexplained:#?}"
    );
    let gone: Vec<_> = allowed.difference(&found).collect();
    assert!(gone.is_empty(), "BY_ID lists functions that don't any more: {gone:#?}");
    for (file, _) in NOT_LOGINS {
        assert!(files.contains(file), "NOT_LOGINS lists a file that's gone: {file}");
    }
}

#[test]
fn a_lookup_by_id_is_noticed_however_its_written() {
    for lookup in [
        r#"db::table("channels").filter(col("id").eq(id)).first().await"#,
        r#"db::table("dvr_recordings as r").filter(col("r.uuid").eq(uuid))"#,
        "db::table(\"series\")\n    .filter(col(\"series.enabled\").eq(true) & col(\"series.id\").eq(id));",
        "Episode::query().find(id)",
        "Channel::query()\n    .filter(Channel::id.is_in(ids))",
        "StreamChannel::find(id, true)",
    ] {
        let source = format!("pub(super) async fn planted(id: i64) {{\n    {lookup}\n}}\n");
        assert_eq!(lookups(&source), BTreeSet::from(["planted".to_owned()]), "{lookup}");
    }
    for query in [
        r#"login.channels().await?.filter(col("channels.id").eq(id)).first().await"#,
        r#"db::table("channels").filter(col("channels.id").eq(col("other.channel_id")))"#,
        r#"db::table("channels").filter(col("playlist_id").eq(id))"#,
        "db::table(\"channels\").count();\n    db::table(\"playlists\").filter(col(\"id\").eq(id))",
    ] {
        let source = format!("async fn planted(id: i64) {{\n    {query}\n}}\n");
        assert_eq!(lookups(&source), BTreeSet::new(), "{query}");
    }
}
