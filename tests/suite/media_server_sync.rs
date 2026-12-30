//! A media server's library sync (`server_sync::sync()`), against a faked Emby, Jellyfin, Plex
//! or WebDAV server and a folder of local media: the movies, series, seasons and episodes it
//! writes, what a later sync refreshes or keeps, and what its cleanup removes. The start and the
//! finish around it are `media_server_lifecycle`'s.

use app::media::server_sync::{self, Outcome};
use app::support::app_time;
use laravel::db::{self, AssertSqlSafe, Json, Values, col};
use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

struct Server {
    integration_id: i64,
    user_id: i64,
}

async fn server(kind: &str, values: Values) -> laravel::Result<Server> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret")
                // Local Media reads this server's folders for an admin only
                .set("is_admin", true),
            "id",
        )
        .await?;
    let integration_id = db::table("media_server_integrations")
        .insert_get_id(
            values
                .set("name", "Home Server")
                .set("type", kind)
                .set("host", "media.test")
                .set("port", 8096)
                .set("api_key", "token")
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok(Server {
        integration_id,
        user_id,
    })
}

/// An integration importing only the libraries `selected` of `available` (`[id, type]`).
fn selecting(selected: Value, available: &[(&str, &str)]) -> Values {
    let available: Vec<Value> = available
        .iter()
        .map(|(id, kind)| json!({"id": id, "name": format!("Library {id}"), "type": kind}))
        .collect();
    Values::new()
        .set("selected_library_ids", selected)
        .set("available_libraries", json!(available))
}

/// `base` with the keys of `changes` over it.
fn with(mut base: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().expect("an object") {
        base[key] = value.clone();
    }
    base
}

fn decoded(url: &str) -> String {
    url.replace("%20", " ").replace("%28", "(").replace("%29", ")")
}

/// The path of a request, and its query as sent.
fn target(request: &Request) -> (String, String) {
    let url = request.url().to_string();
    let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let path = rest.find('/').map_or("/", |slash| &rest[slash..]);
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    (decoded(path), query.to_owned())
}

fn parameter(query: &str, name: &str) -> String {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .unwrap_or_default()
        .to_owned()
}

/// The server's answer: first what `feed.fail` holds for a part of the URL (`[status, body]`),
/// then the kind's own.
fn answer(kind: &str, feed: &Value, request: &Request) -> client::FakeResponse {
    let url = decoded(request.url());
    for (part, failure) in feed["fail"].as_object().into_iter().flatten() {
        if url.contains(part.as_str()) {
            return client::response()
                .status(u16::try_from(failure[0].as_u64().expect("a status")).expect("a status"))
                .body(failure[1].as_str().expect("a body").to_owned());
        }
    }
    let (path, query) = target(request);
    match kind {
        "webdav" => webdav_answer(feed, &path),
        "plex" => match (path.as_str(), feed.get(&path)) {
            ("/", _) => client::response().json(json!({"MediaContainer": {}})),
            (_, Some(items)) => {
                let key = if path == "/library/sections" {
                    "Directory"
                } else {
                    "Metadata"
                };
                client::response().json(json!({"MediaContainer": {key: items}}))
            }
            // An empty listing has no `Metadata`
            _ => client::response().json(json!({"MediaContainer": {"size": 0}})),
        },
        _ => emby_answer(feed, &path, &query),
    }
}

/// Emby's and Jellyfin's: `movies` and `series` (each item in the library its `Library` names),
/// `seasons` by series, `episodes` by season and a series' `details`.
fn emby_answer(feed: &Value, path: &str, query: &str) -> client::FakeResponse {
    let items =
        |items: &Value| client::response().json(json!({"Items": items.as_array().cloned().unwrap_or_default()}));
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    match parts[..] {
        ["System", "Info", "Public"] => client::response().json(json!({"ServerName": "Home"})),
        ["Library", "VirtualFolders"] => client::response().json(feed["libraries"].clone()),
        ["Users"] => client::response().json(json!([
            {"Id": "guest", "Policy": {"IsAdministrator": false}},
            {"Id": "admin", "Policy": {"IsAdministrator": true}},
        ])),
        ["Users", _, "Views"] => items(&feed["libraries"]),
        ["Users", _, "Items", id] => match feed["details"].get(id) {
            Some(details) => client::response().json(details.clone()),
            None => client::response().json(json!({})),
        },
        ["Items"] => {
            let kind = if parameter(query, "IncludeItemTypes") == "Movie" {
                "movies"
            } else {
                "series"
            };
            let library = parameter(query, "ParentId");
            let start: usize = parameter(query, "StartIndex").parse().expect("a start");
            let limit: usize = parameter(query, "Limit").parse().expect("a limit");
            let found: Vec<Value> = feed[kind]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| library.is_empty() || item["Library"] == library.as_str())
                .cloned()
                .collect();
            let page: Vec<Value> = found.iter().skip(start).take(limit).cloned().collect();
            client::response().json(json!({"Items": page, "TotalRecordCount": found.len()}))
        }
        ["Shows", series, "Seasons"] => items(&feed["seasons"][series]),
        ["Shows", _, "Episodes"] => items(&feed["episodes"][parameter(query, "SeasonId")]),
        _ => client::response().status(404),
    }
}

/// WebDAV's: each folder's entries by path (a folder's name ending in `/`), and a file's text.
fn webdav_answer(feed: &Value, path: &str) -> client::FakeResponse {
    let folder = if path == "/" { "/" } else { path.trim_end_matches('/') };
    if folder == "/" {
        return client::response().status(207).body(multistatus("/", &[]));
    }
    match &feed[folder] {
        Value::Array(entries) => client::response().status(207).body(multistatus(folder, entries)),
        Value::String(text) => client::response().body(text.clone()),
        _ => client::response().status(404),
    }
}

fn multistatus(folder: &str, entries: &[Value]) -> String {
    let response = |href: &str| {
        let kind = if href.ends_with('/') { "<d:collection/>" } else { "" };
        let href = href.replace(' ', "%20");
        format!(
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype>\
             </d:prop></d:propstat></d:response>"
        )
    };
    let folder = format!("{}/", folder.trim_end_matches('/'));
    let listed: String = entries
        .iter()
        .map(|entry| response(&format!("{folder}{}", entry.as_str().expect("a name"))))
        .collect();
    format!(
        "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\">{}{listed}</d:multistatus>",
        response(&folder)
    )
}

/// An Emby movie, in the genre's group.
fn movie(id: &str, name: &str, genre: &str) -> Value {
    json!({"Id": id, "Name": name, "Genres": [genre], "MediaSources": [{"Container": "MKV"}]})
}

fn show(id: &str, name: &str, genre: &str) -> Value {
    json!({"Id": id, "Name": name, "Genres": [genre]})
}

fn numbered(id: &str, name: &str, number: i64) -> Value {
    json!({"Id": id, "Name": name, "IndexNumber": number, "MediaSources": [{"Container": "mkv"}]})
}

/// Two movies and two shows, each show with a season of two episodes.
fn library() -> Value {
    json!({
        "movies": [movie("m1", "Alpha", "Drama"), movie("m2", "Beta", "Comedy")],
        "series": [show("s1", "First Show", "Crime"), show("s2", "Second Show", "Sci-Fi")],
        "seasons": {"s1": [numbered("s1-1", "Season 1", 1)], "s2": [numbered("s2-1", "Season 1", 1)]},
        "episodes": {
            "s1-1": [numbered("e11", "Pilot", 1), numbered("e12", "Next", 2)],
            "s2-1": [numbered("e21", "Start", 1), numbered("e22", "End", 2)],
        },
    })
}

impl Server {
    async fn sync(&self, batch: &str, feed: &Value) -> laravel::Result<Outcome> {
        Ok(self.sync_requests(batch, feed, &app_time::timezone(None)).await?.0)
    }

    /// A sync, with the URLs it requested.
    async fn sync_requests(
        &self,
        batch: &str,
        feed: &Value,
        timezone: &TimeZone,
    ) -> laravel::Result<(Outcome, Vec<String>)> {
        let options = server_sync::start(self.integration_id, batch.to_owned(), timezone)
            .await?
            .expect("the sync started");
        let (kind, feed) = (options.kind.clone(), feed.clone());
        let http = client::fake().with("*", move |request: &Request| answer(&kind, &feed, request));
        let outcome = server_sync::sync(&options, timezone).await?;
        let requested = http.sent().iter().map(|request| decoded(request.url())).collect();
        Ok((outcome, requested))
    }

    /// A sync that has to go through without an error.
    async fn synced(&self, batch: &str, feed: &Value) -> laravel::Result<Outcome> {
        let outcome = self.sync(batch, feed).await?;
        assert_eq!((&outcome.error, &outcome.stats.errors), (&None, &vec![]), "{batch}");
        Ok(outcome)
    }

    async fn configure(&self, values: Values) -> laravel::Result<()> {
        db::table("media_server_integrations")
            .filter(col("id").eq(self.integration_id))
            .update(values)
            .await?;
        Ok(())
    }

    async fn playlist_id(&self) -> laravel::Result<i64> {
        Ok(db::table("media_server_integrations")
            .filter(col("id").eq(self.integration_id))
            .value::<Option<i64>>("playlist_id")
            .await?
            .flatten()
            .expect("the integration's playlist"))
    }

    /// Every row of a table in the playlist, by id (a group the cleanup trashed left out).
    async fn rows(&self, table: &str) -> laravel::Result<Vec<Value>> {
        let rows: Vec<(i64, Json<Value>)> = db::table(table)
            .select([
                db::raw!("id").alias("id"),
                db::raw!(AssertSqlSafe(format!("to_jsonb({table})"))).alias("row"),
            ])
            .filter(col("playlist_id").eq(self.playlist_id().await?))
            .order_by(col("id").asc())
            .get()
            .await?;
        Ok(rows
            .into_iter()
            .map(|(_, row)| row.0)
            .filter(|row| row.get("deleted_at").is_none_or(Value::is_null))
            .collect())
    }

    /// Those rows' values of `columns`, a list a row.
    async fn table<const N: usize>(&self, table: &str, columns: [&str; N]) -> laravel::Result<Value> {
        Ok(self
            .rows(table)
            .await?
            .iter()
            .map(|row| columns.map(|column| row[column].clone()).to_vec())
            .collect())
    }

    /// One row, by its name (an episode's title).
    async fn row(&self, table: &str, name: &str) -> laravel::Result<Value> {
        let column = if table == "episodes" { "title" } else { "name" };
        Ok(self
            .rows(table)
            .await?
            .into_iter()
            .find(|row| row[column] == name)
            .unwrap_or_else(|| panic!("no {name} in {table}")))
    }

    async fn set(&self, table: &str, name: &str, values: Values) -> laravel::Result<()> {
        let id = self.row(table, name).await?["id"].as_i64().expect("an id");
        db::table(table).filter(col("id").eq(id)).update(values).await?;
        Ok(())
    }

    /// The titles of the whole library: movies, series, seasons and episodes.
    async fn titles(&self) -> laravel::Result<[Vec<String>; 4]> {
        let mut titles = [const { Vec::new() }; 4];
        for (listed, (table, column)) in titles.iter_mut().zip([
            ("channels", "name"),
            ("series", "name"),
            ("seasons", "name"),
            ("episodes", "title"),
        ]) {
            for row in self.rows(table).await? {
                listed.push(row[column].as_str().expect("a title").to_owned());
            }
            listed.sort();
        }
        Ok(titles)
    }
}

/// The signed proxy URL a row holds, without what comes before and after its path.
fn proxied(value: &Value) -> &str {
    let url = value.as_str().expect("a URL");
    let path = url.find("/media-server/").expect("a proxy URL");
    let (path, query) = url[path..].split_once('?').expect("a signed URL");
    assert!(query.contains("signature="), "{url}");
    path.splitn(4, '/').last().expect("the item")
}

// What the cleanup removes, and when it doesn't

#[laravel::test]
async fn an_answer_that_is_no_listing_removes_nothing(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    let before = server.titles().await?;

    // A sign-in or maintenance page a reverse proxy answers with a 200
    let feed = json!({"fail": {"/Items?": [200, "<html>Down for maintenance</html>"]}});
    let outcome = server.sync("two", &feed).await?;

    assert!(outcome.error.is_some());
    assert_eq!(server.titles().await?, before);
    Ok(())
}

// Plex

/// Two movie sections and a show section, the show with one season of two episodes.
fn plex_library() -> Value {
    let item = |key: &str, title: &str, genre: &str| json!({"ratingKey": key, "title": title, "Genre": [{"tag": genre}], "Media": [{"container": "mkv"}]});
    let numbered = |key: &str, title: &str, index: i64| json!({"ratingKey": key, "title": title, "index": index});
    json!({
        "/library/sections": [
            {"key": "1", "type": "movie", "title": "Films"},
            {"key": "2", "type": "movie", "title": "Kids"},
            {"key": "3", "type": "show", "title": "TV"},
            {"key": "4", "type": "artist", "title": "Music"},
        ],
        "/library/sections/1/all": [
            with(item("10", "Alpha", "Drama"), json!({"Guid": [{"id": "tmdb://42"}, {"id": "imdb://tt44"}]})),
        ],
        "/library/sections/2/all": [item("11", "Beta", "Family")],
        "/library/sections/3/all": [item("20", "First Show", "Crime")],
        "/library/metadata/20": [with(
            item("20", "First Show", "Crime"),
            json!({"summary": "A series plot", "Guid": [{"id": "tvdb://8"}]}),
        )],
        "/library/metadata/20/children": [numbered("21", "Season 1", 1)],
        "/library/metadata/21/children": [numbered("22", "Pilot", 1), numbered("23", "Next", 2)],
    })
}

#[laravel::test]
async fn a_failed_plex_request_removes_nothing(_app: Application) -> laravel::Result<()> {
    let server = server("plex", Values::new()).await?;
    server.synced("one", &plex_library()).await?;
    let before = server.titles().await?;

    // The list of sections, then one section
    for (batch, part) in [("two", "/library/sections"), ("three", "/library/sections/2/all")] {
        let failing = with(plex_library(), json!({"fail": {part: [500, "down"]}}));
        let outcome = server.sync(batch, &failing).await?;
        assert!(outcome.error.is_some(), "{part}");
        assert_eq!(server.titles().await?, before, "{part}");
    }
    // The show's seasons, then its season's episodes
    for (batch, part) in [("four", "/metadata/20/children"), ("five", "/metadata/21/children")] {
        let failing = with(plex_library(), json!({"fail": {part: [500, "down"]}}));
        let outcome = server.sync(batch, &failing).await?;
        assert_eq!((outcome.error, outcome.stats.errors.len()), (None, 1), "{part}");
        assert_eq!(server.titles().await?, before, "{part}");
    }
    Ok(())
}

// WebDAV

fn webdav_values() -> Values {
    Values::new()
        .set("webdav_username", "user")
        .set("webdav_password", "pass")
        .set(
            "local_media_paths",
            json!([
                {"path": "/Films", "name": "My Films", "type": "movies"},
                {"path": "/Shows", "name": "My Shows", "type": "tvshows"},
            ]),
        )
}

fn webdav_library() -> Value {
    json!({
        "/Films": ["Alpha (2020).mkv", "Sub/", "notes.txt"],
        "/Films/Sub": ["Beta (2019).mkv"],
        "/Shows": ["First Show/", "Second Show/"],
        "/Shows/First Show": ["Season 1/"],
        "/Shows/First Show/Season 1": ["First Show S01E01 - Pilot.mkv", "First Show S01E02 - Next.mkv"],
        "/Shows/Second Show": ["Second Show S01E05.mkv"],
    })
}

#[laravel::test]
async fn a_webdav_folder_that_fails_removes_nothing(_app: Application) -> laravel::Result<()> {
    let server = server("webdav", webdav_values()).await?;
    server.synced("one", &webdav_library()).await?;
    let before = server.titles().await?;

    // Not the first path: the connection test reads that one
    for (batch, part, answer) in [
        ("two", "/Films/Sub/", json!([500, "down"])),
        ("three", "/Shows/", json!([503, "busy"])),
        ("four", "/Shows/First Show/Season 1/", json!([500, "down"])),
        (
            "five",
            "/Shows/Second Show/",
            json!([200, "<html>Down for maintenance</html>"]),
        ),
    ] {
        let failing = with(webdav_library(), json!({"fail": {part: answer}}));
        let outcome = server.sync(batch, &failing).await?;
        assert_eq!(server.titles().await?, before, "{part}");
        assert_eq!((outcome.error, outcome.stats.errors.len()), (None, 1), "{part}");
        assert!(
            outcome.stats.errors[0].starts_with(&format!("Folder '{}' ", part.trim_end_matches('/'))),
            "{:?}",
            outcome.stats.errors
        );
    }
    Ok(())
}
