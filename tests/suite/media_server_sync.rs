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

// Emby and Jellyfin: what a sync writes

#[laravel::test]
async fn imports_a_movie_as_a_vod_channel(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    let film = json!({
        "Id": "m1", "Name": "Alpha", "OriginalTitle": "Alfa", "Genres": ["Drama"],
        "Overview": "A plot", "ProductionYear": 2021, "CommunityRating": 7.5, "OfficialRating": "PG-13",
        "PremiereDate": "2021-03-04T00:00:00.0000000Z", "DateCreated": "2026-05-06T07:08:09.0000000Z",
        "RunTimeTicks": 54_000_000_000_i64, "ProductionLocations": ["France", "Italy"],
        "MediaSources": [{"Container": "MKV"}], "ImageTags": {"Logo": "tag"},
        "ProviderIds": {"Tmdb": "42", "Tvdb": "43", "Imdb": "tt44"},
        "Studios": [{"Name": "Studio One", "Id": 9}],
        "People": [
            {"Name": "Ann Actor", "Type": "Actor", "Role": "Lead", "Id": "p1", "PrimaryImageTag": "tag"},
            {"Name": "Dee Director", "Type": "Director"},
        ],
    });

    let outcome = server.synced("one", &json!({"movies": [film]})).await?;

    assert_eq!((outcome.stats.movies_synced, outcome.stats.groups_created), (1, 1));
    let channel = server.row("channels", "Alpha").await?;
    let group = server.row("groups", "Drama").await?;
    assert_eq!(
        json!([
            channel["title"],
            channel["is_vod"],
            channel["enabled"],
            channel["group"],
            channel["group_id"],
            channel["container_extension"],
            channel["year"],
            channel["rating"],
            channel["user_id"],
            channel["tmdb_id"],
            channel["tvdb_id"],
            channel["imdb_id"],
            channel["source_added_at"],
            channel["source_id"],
            group["type"],
        ]),
        json!([
            "Alpha",
            true,
            true,
            "Drama",
            group["id"],
            "mkv",
            "2021",
            "7.5",
            server.user_id,
            "42",
            "43",
            "tt44",
            "2026-05-06T07:08:09",
            format!("media-server-{}-m1", server.integration_id),
            "vod",
        ])
    );
    assert_eq!(proxied(&channel["url"]), "stream/m1.mkv");
    assert_eq!(proxied(&channel["logo"]), "image/m1/Primary");
    let info = &channel["info"];
    assert_eq!(
        json!([
            info["o_name"],
            info["plot"],
            info["genre"],
            info["release_date"],
            info["duration"],
            info["duration_secs"],
            info["episode_run_time"],
            info["country"],
            info["mpaa_rating"],
            info["director"],
            info["actors"],
            info["studios"],
        ]),
        json!([
            "Alfa", "A plot", "Drama", "2021-03-04", "01:30:00",
            5400, 90, "France, Italy", "PG-13",
            "Dee Director", "Ann Actor", [{"id": null, "name": "Studio One", "logo": null}],
        ])
    );
    assert_eq!(proxied(&info["clearlogo"]), "image/m1/Logo");
    assert_eq!(info["cast_list"][0]["character"], "Lead");
    assert_eq!(proxied(&info["cast_list"][0]["photo"]), "image/p1/Primary");
    Ok(())
}

#[laravel::test]
async fn imports_a_series_with_its_seasons_and_episodes(_app: Application) -> laravel::Result<()> {
    let server = server("jellyfin", Values::new()).await?;
    let feed = with(
        library(),
        json!({
            "movies": [],
            "series": [show("s1", "First Show", "Crime")],
            // The details win over the listing
            "details": {"s1": {
                "Overview": "A series plot", "CommunityRating": 8.1, "PremiereDate": "2020-01-02T00:00:00Z",
                "OfficialRating": "TV-MA", "ProviderIds": {"Tmdb": "7", "Tvdb": "8", "Imdb": "tt9"},
                "Studios": [{"Name": "Network One"}], "BackdropImageTags": ["a", "b"],
                "People": [{"Name": "Ann Actor", "Type": "Actor"}, {"Name": "Dee Director", "Type": "Director"}],
            }},
            "episodes": {"s1-1": [
                {
                    "Id": "e11", "Name": "Pilot", "IndexNumber": 1, "Overview": "It starts",
                    "RunTimeTicks": 27_000_000_000_i64, "PremiereDate": "2020-01-02T00:00:00Z",
                    "DateCreated": "2026-05-06T07:08:09Z", "ProviderIds": {"Tmdb": "71"},
                    "MediaSources": [{"Container": "mp4", "Bitrate": 5000}],
                },
                {"Id": "e12", "IndexNumber": 2},
            ]},
        }),
    );

    let outcome = server.synced("one", &feed).await?;

    assert_eq!(
        (
            outcome.stats.series_synced,
            outcome.stats.episodes_synced,
            outcome.stats.categories_created
        ),
        (1, 2, 1)
    );
    let series = server.row("series", "First Show").await?;
    let category = server.row("categories", "Crime").await?;
    assert_eq!(
        json!([
            series["enabled"],
            series["category_id"],
            series["genre"],
            series["plot"],
            series["cast"],
            series["director"],
            series["release_date"],
            series["rating"],
            series["rating_5based"],
            series["tmdb_id"],
            series["tvdb_id"],
            series["imdb_id"],
            series["metadata"]["official_rating"],
            series["metadata"]["networks"][0]["name"],
        ]),
        json!([
            true,
            category["id"],
            "Crime",
            "A series plot",
            "Ann Actor",
            "Dee Director",
            "2020-01-02",
            "8.1",
            4.1,
            "7",
            "8",
            "tt9",
            "TV-MA",
            "Network One",
        ])
    );
    assert_eq!(series["backdrop_path"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        server.table("seasons", ["name", "season_number", "series_id"]).await?,
        json!([["Season 1", 1, series["id"]]])
    );
    assert_eq!(
        server
            .table(
                "episodes",
                [
                    "title",
                    "season",
                    "episode_num",
                    "container_extension",
                    "plot",
                    "enabled"
                ]
            )
            .await?,
        json!([
            ["Pilot", 1, 1, "mp4", "It starts", true],
            ["Episode 2", 1, 2, "ts", null, true],
        ])
    );
    let pilot = server.row("episodes", "Pilot").await?;
    assert_eq!(proxied(&pilot["url"]), "stream/e11.mp4");
    assert_eq!(
        json!([
            pilot["info"]["duration"],
            pilot["info"]["duration_secs"],
            pilot["info"]["release_date"],
            pilot["info"]["bitrate"],
            pilot["info"]["tmdb_id"],
            pilot["added"],
        ]),
        json!(["00:45:00", 2700, "2020-01-02", 5000, 71, "1778051289"])
    );
    Ok(())
}

#[laravel::test]
async fn keeps_an_added_date_at_the_same_moment_in_any_timezone(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    let timezone = TimeZone::get("America/New_York").expect("the timezone");
    let feed = json!({
        "movies": [with(movie("m1", "Alpha", "Drama"), json!({"DateCreated": "2026-05-06T02:08:09Z"}))],
        "series": [show("s1", "First Show", "Crime")],
        "seasons": {"s1": [numbered("s1-1", "Season 1", 1)]},
        "episodes": {"s1-1": [with(numbered("e11", "Pilot", 1), json!({"DateCreated": "2026-05-06T02:08:09Z"}))]},
    });

    let (outcome, _) = server.sync_requests("one", &feed, &timezone).await?;

    assert_eq!(outcome.stats.errors, Vec::<String>::new());
    // A channel's in the editor's own time, an episode's as a Unix time
    assert_eq!(
        server.table("channels", ["source_added_at"]).await?,
        json!([["2026-05-05T22:08:09"]])
    );
    assert_eq!(server.table("episodes", ["added"]).await?, json!([["1778033289"]]));
    Ok(())
}

#[laravel::test]
async fn groups_by_every_genre_or_only_the_first(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new().set("genre_handling", "primary")).await?;
    let feed = json!({
        "movies": [
            with(movie("m1", "Alpha", ""), json!({"Genres": ["Drama", "War"]})),
            with(movie("m2", "Beta", ""), json!({"Genres": []})),
        ],
        "series": [with(show("s1", "First Show", ""), json!({"Genres": ["Crime", "Noir"]}))],
    });

    server.synced("one", &feed).await?;

    let genres = |rows: Vec<Value>| rows.iter().map(|row| row["info"]["genre"].clone()).collect::<Value>();
    assert_eq!(
        server.table("channels", ["name", "group"]).await?,
        json!([["Alpha", "Drama"], ["Beta", "Uncategorized"]])
    );
    assert_eq!(
        genres(server.rows("channels").await?),
        json!(["Drama", "Uncategorized"])
    );
    assert_eq!(server.table("series", ["genre"]).await?, json!([["Crime"]]));

    server.configure(Values::new().set("genre_handling", "all")).await?;
    server.synced("two", &feed).await?;
    assert_eq!(
        genres(server.rows("channels").await?),
        json!(["Drama, War", "Uncategorized"])
    );
    Ok(())
}

// Emby and Jellyfin: what a sync asks for

#[laravel::test]
async fn reads_a_long_library_page_by_page(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new().set("import_series", false)).await?;
    let films: Vec<Value> = (0..201)
        .map(|number| movie(&format!("m{number}"), &format!("Film {number}"), "Drama"))
        .collect();
    let feed = json!({"movies": films});

    let (outcome, requested) = server.sync_requests("one", &feed, &app_time::timezone(None)).await?;

    assert_eq!((outcome.error, outcome.stats.movies_synced), (None, 201));
    let starts: Vec<String> = requested
        .iter()
        .filter(|url| url.contains("/Items?"))
        .map(|url| parameter(url, "StartIndex"))
        .collect();
    assert_eq!(starts, ["0", "200"]);

    // A later page that fails fails the sync, and removes nothing
    let failing = with(feed, json!({"fail": {"StartIndex=200": [500, "down"]}}));
    let outcome = server.sync("two", &failing).await?;

    let error = outcome.error.expect("the failed page");
    assert!(
        error.starts_with("Failed to fetch movies from the media server"),
        "{error}"
    );
    assert_eq!(outcome.stats.movies_removed, 0);
    assert_eq!(server.rows("channels").await?.len(), 201);
    Ok(())
}

#[laravel::test]
async fn reads_only_the_selected_libraries(_app: Application) -> laravel::Result<()> {
    let server = server(
        "emby",
        selecting(
            json!(["films", "mix"]),
            &[
                ("films", "movies"),
                ("kids", "movies"),
                ("tv", "tvshows"),
                ("mix", "mixed"),
            ],
        ),
    )
    .await?;
    let within = |item: Value, library: &str| with(item, json!({"Library": library}));
    let feed = json!({
        "libraries": [{"ItemId": "films"}, {"ItemId": "kids"}, {"ItemId": "tv"}, {"ItemId": "mix"}],
        "movies": [
            within(movie("m1", "Alpha", "Drama"), "films"),
            within(movie("m2", "Beta", "Drama"), "kids"),
            within(movie("m3", "Gamma", "Drama"), "mix"),
        ],
        "series": [within(show("s1", "First Show", "Crime"), "tv"), within(show("s2", "Second Show", "Crime"), "mix")],
    });

    server.synced("one", &feed).await?;

    let [movies, series, ..] = server.titles().await?;
    assert_eq!(
        (movies, series),
        (vec!["Alpha".into(), "Gamma".into()], vec!["Second Show".to_owned()])
    );

    // No library of a type picked: nothing of it, not the whole server
    server
        .configure(Values::new().set("selected_library_ids", json!(["films"])))
        .await?;
    let (outcome, requested) = server.sync_requests("two", &feed, &app_time::timezone(None)).await?;
    assert_eq!((outcome.error, outcome.stats.series_removed), (None, 1));
    assert!(!requested.iter().any(|url| url.contains("IncludeItemTypes=Series")));
    let [movies, series, ..] = server.titles().await?;
    assert_eq!((movies, series), (vec!["Alpha".to_owned()], vec![]));
    Ok(())
}

#[laravel::test]
async fn reports_a_selected_library_the_server_lost(_app: Application) -> laravel::Result<()> {
    let server = server(
        "emby",
        selecting(json!(["films", "old"]), &[("films", "movies"), ("old", "movies")]),
    )
    .await?;
    let feed = json!({
        "libraries": [{"ItemId": "films"}],
        "movies": [with(movie("m1", "Alpha", "Drama"), json!({"Library": "films"}))],
    });

    let outcome = server.sync("one", &feed).await?;

    assert_eq!(
        (outcome.error, outcome.stats.errors, outcome.stats.movies_synced),
        (None, vec!["Missing libraries: Library old".to_owned()], 1)
    );
    let warned: i64 = db::table("notifications")
        .filter(col("notifiable_id").eq(server.user_id))
        .count()
        .await? as i64;
    assert_eq!(warned, 1);
    Ok(())
}

#[laravel::test]
async fn asks_as_the_signed_in_user_only_with_a_user_login(_app: Application) -> laravel::Result<()> {
    let server = server("jellyfin", Values::new()).await?;
    let scoped = |requested: &[String]| {
        requested
            .iter()
            .filter(|url| url.contains("/Items?") || url.contains("/Seasons") || url.contains("/Episodes"))
            .filter(|url| url.contains("UserId=me"))
            .count()
    };
    let timezone = app_time::timezone(None);

    let (_, requested) = server.sync_requests("one", &library(), &timezone).await?;
    assert_eq!(scoped(&requested), 0);
    // An API key reads the details as the first administrator
    assert!(requested.iter().any(|url| url.contains("/Users/admin/Items/s1")));

    server
        .configure(
            Values::new()
                .set("auth_method", "user")
                .set("server_username", "me")
                .set("server_user_id", "me"),
        )
        .await?;
    let (outcome, requested) = server.sync_requests("two", &library(), &timezone).await?;
    assert_eq!(outcome.error, None);
    // The two listings, then each show's seasons and episodes
    assert_eq!(scoped(&requested), 6);
    assert!(requested.iter().any(|url| url.contains("/Users/me/Items/s1")));
    assert!(!requested.iter().any(|url| url.ends_with("/Users")));
    Ok(())
}

// What a later sync refreshes and keeps

#[laravel::test]
async fn refreshes_a_movie_and_keeps_what_the_server_stopped_sending(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    let film = with(
        movie("m1", "Alpha", "Drama"),
        json!({
            "Overview": "Old plot", "ProviderIds": {"Tmdb": "42", "Imdb": "tt44"},
            "DateCreated": "2026-05-06T07:08:09Z",
        }),
    );
    server.synced("one", &json!({"movies": [film]})).await?;
    let before = server.row("channels", "Alpha").await?;
    server
        .set(
            "channels",
            "Alpha",
            Values::new().set("enabled", false).set("channel", 7),
        )
        .await?;
    db::table("groups")
        .filter(col("id").eq(before["group_id"].as_i64()))
        .update(Values::new().set("deleted_at", app_time::instant()))
        .await?;

    let changed = with(
        movie("m1", "Alpha Redux", "Drama"),
        json!({"Overview": "New plot", "ProviderIds": {}, "DateCreated": "0001-01-01T00:00:00Z"}),
    );
    let outcome = server.synced("two", &json!({"movies": [changed]})).await?;

    let after = server.row("channels", "Alpha Redux").await?;
    assert_eq!(
        json!([
            after["id"],
            after["uuid"],
            after["group_id"],
            after["info"]["plot"],
            after["channel"]
        ]),
        json!([before["id"], before["uuid"], before["group_id"], "New plot", 7])
    );
    assert_eq!(
        json!([after["tmdb_id"], after["imdb_id"], after["source_added_at"]]),
        json!([before["tmdb_id"], "tt44", "2026-05-06T07:08:09"])
    );
    // The sync switches it back on, and restores the trashed group
    assert_eq!((&after["enabled"], outcome.enabled_changed), (&json!(true), true));
    assert_eq!(server.table("groups", ["name"]).await?, json!([["Drama"]]));
    Ok(())
}

#[laravel::test]
async fn keeps_a_movie_tmdb_enriched(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    let film = |plot: &str| {
        with(
            movie("m1", "Alpha", "Drama"),
            json!({
                "Overview": plot, "OfficialRating": "PG", "Studios": [{"Name": "Server Studio"}],
                "People": [{"Name": "Server Actor", "Type": "Actor"}],
            }),
        )
    };
    server.synced("one", &json!({"movies": [film("Server plot")]})).await?;

    // Not enriched yet: the server's values follow the server
    server.synced("two", &json!({"movies": [film("Newer plot")]})).await?;
    let channel = server.row("channels", "Alpha").await?;
    assert_eq!(channel["info"]["plot"], "Newer plot");

    let enriched = with(
        channel["info"].clone(),
        json!({
            "plot": "TMDB plot", "genre": "Thriller", "related_tmdb": [], "vote_count": 10, "studios": [],
            "cast_list": [{"id": 5, "name": "TMDB Actor"}], "clearlogo": "https://image.tmdb.org/logo.png",
        }),
    );
    let group_id: i64 = db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", "Thriller")
                .set("name_internal", "Thriller")
                .set("playlist_id", server.playlist_id().await?)
                .set("user_id", server.user_id)
                .set("type", "vod")
                .set("import_batch_no", "tmdb"),
            "id",
        )
        .await?;
    server
        .set(
            "channels",
            "Alpha",
            Values::new()
                .set("info", enriched)
                .set("group", "Thriller")
                .set("group_internal", "Thriller")
                .set("group_id", group_id),
        )
        .await?;

    server
        .synced("three", &json!({"movies": [film("Server plot again")]}))
        .await?;

    let channel = server.row("channels", "Alpha").await?;
    assert_eq!(
        json!([channel["group"], channel["group_id"]]),
        json!(["Thriller", group_id])
    );
    let info = &channel["info"];
    assert_eq!(
        json!([
            info["plot"],
            info["genre"],
            info["cast_list"][0]["name"],
            info["clearlogo"],
            info["vote_count"]
        ]),
        json!([
            "TMDB plot",
            "Thriller",
            "TMDB Actor",
            "https://image.tmdb.org/logo.png",
            10
        ])
    );
    // TMDB had no studios: the server's fill in
    assert_eq!(info["studios"][0]["name"], "Server Studio");
    // The cleanup leaves the group in use alone
    assert!(server.row("groups", "Thriller").await?["deleted_at"].is_null());
    Ok(())
}

#[laravel::test]
async fn keeps_a_series_and_an_episode_tmdb_enriched(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    let feed = |plot: &str| {
        json!({
            "series": [with(show("s1", "First Show", "Crime"), json!({
                "Overview": plot, "CommunityRating": 6, "Studios": [{"Name": "Server Network"}],
            }))],
            "seasons": {"s1": [numbered("s1-1", "Season 1", 1)]},
            "episodes": {"s1-1": [with(numbered("e11", "Pilot", 1), json!({
                "Overview": plot, "CommunityRating": 6, "RunTimeTicks": 27_000_000_000_i64,
            }))]},
        })
    };
    server.synced("one", &feed("Server plot")).await?;
    server.synced("two", &feed("Newer plot")).await?;
    let series = server.row("series", "First Show").await?;
    let episode = server.row("episodes", "Pilot").await?;
    assert_eq!(
        json!([series["plot"], episode["plot"], episode["info"]["rating"]]),
        json!(["Newer plot", "Newer plot", 6])
    );

    server
        .set(
            "series",
            "First Show",
            Values::new()
                .set("plot", "TMDB plot")
                .set("genre", "Mystery")
                .set("rating", "9.1")
                .set("cover", "https://image.tmdb.org/cover.png")
                .set(
                    "metadata",
                    with(
                        series["metadata"].clone(),
                        json!({"related_tmdb": [], "vote_count": 5, "networks": [{"name": "TMDB Network"}]}),
                    ),
                ),
        )
        .await?;
    let still = "https://image.tmdb.org/still.png";
    server
        .set(
            "episodes",
            "Pilot",
            Values::new().set("tmdb_id", 71).set("cover", still).set(
                "info",
                with(
                    episode["info"].clone(),
                    json!({"movie_image": still, "rating": 9, "vote_count": 5, "crew": ["TMDB"]}),
                ),
            ),
        )
        .await?;

    server.synced("three", &feed("Server plot again")).await?;

    let series = server.row("series", "First Show").await?;
    assert_eq!(
        json!([
            series["plot"],
            series["genre"],
            series["rating"],
            series["cover"],
            series["metadata"]["vote_count"],
            series["metadata"]["networks"][0]["name"],
        ]),
        json!([
            "TMDB plot",
            "Mystery",
            "9.1",
            "https://image.tmdb.org/cover.png",
            5,
            "TMDB Network"
        ])
    );
    let episode = server.row("episodes", "Pilot").await?;
    let info = &episode["info"];
    assert_eq!(
        json!([
            episode["cover"],
            info["movie_image"],
            info["rating"],
            info["crew"],
            info["tmdb_id"],
            info["duration"]
        ]),
        json!([still, still, 9, ["TMDB"], 71, "00:45:00"])
    );
    Ok(())
}

/// One movie and one show of a genre each.
fn of_genre(film: Value, series: Value) -> Value {
    json!({
        "movies": [with(movie("m1", "Alpha", ""), json!({"Genres": film}))],
        "series": [with(show("s1", "First Show", ""), json!({"Genres": series}))],
    })
}

impl Server {
    /// Alpha's group and genre, then First Show's category and genre.
    async fn genres(&self) -> laravel::Result<Value> {
        let film = self.row("channels", "Alpha").await?;
        let series = self.row("series", "First Show").await?;
        let categories = self.rows("categories").await?;
        let groups = self.rows("groups").await?;
        let named = |rows: &[Value], id: &Value| {
            let row = rows.iter().find(|row| row["id"] == *id).expect("its group");
            row["name"].clone()
        };
        assert_eq!(film["group"], named(&groups, &film["group_id"]));
        Ok(json!([
            film["group"],
            film["info"]["genre"],
            named(&categories, &series["category_id"]),
            series["genre"]
        ]))
    }
}

#[laravel::test]
async fn follows_a_genre_changed_on_the_server(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new().set("genre_handling", "all")).await?;
    server
        .synced("one", &of_genre(json!(["Drama", "War"]), json!(["Crime"])))
        .await?;
    // As synced before the sync kept the server's genres
    for (table, column) in [("channels", "info"), ("series", "metadata")] {
        for row in server.rows(table).await? {
            let mut kept = row[column].clone();
            kept.as_object_mut().expect("an object").remove("media_server_genre");
            db::table(table)
                .filter(col("id").eq(row["id"].as_i64()))
                .update(Values::new().set(column, kept))
                .await?;
        }
    }

    let outcome = server
        .synced("two", &of_genre(json!(["Comedy"]), json!(["Noir", "Crime"])))
        .await?;

    assert_eq!(
        server.genres().await?,
        json!(["Comedy", "Comedy", "Noir", "Noir, Crime"])
    );
    // Nothing is left in the old ones
    assert_eq!((outcome.stats.groups_removed, outcome.stats.categories_removed), (1, 1));

    // Listed without genres, they stay, and follow the next ones
    server.synced("three", &of_genre(json!([]), json!([]))).await?;
    assert_eq!(
        server.genres().await?,
        json!(["Comedy", "Comedy", "Noir", "Noir, Crime"])
    );
    server
        .synced("four", &of_genre(json!(["Horror"]), json!(["Drama"])))
        .await?;
    assert_eq!(server.genres().await?, json!(["Horror", "Horror", "Drama", "Drama"]));
    Ok(())
}

#[laravel::test]
async fn keeps_a_genre_or_group_someone_else_set(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    let playlist = of_genre(json!(["Drama"]), json!(["Crime"]));
    let others = json!({
        "movies": [movie("m1", "Alpha", "Drama"), movie("m2", "Beta", "Comedy")],
        "series": [show("s1", "First Show", "Crime"), show("s2", "Second Show", "Noir")],
    });
    server.synced("one", &others).await?;

    // The user's own move: only the group and the category change
    let comedy = server.row("groups", "Comedy").await?["id"].as_i64();
    let noir = server.row("categories", "Noir").await?["id"].as_i64();
    server
        .set(
            "channels",
            "Alpha",
            Values::new().set("group", "Comedy").set("group_id", comedy),
        )
        .await?;
    server
        .set("series", "First Show", Values::new().set("category_id", noir))
        .await?;
    for (batch, feed) in [
        ("two", &playlist),
        ("three", &of_genre(json!(["War"]), json!(["Western"]))),
    ] {
        server.synced(batch, feed).await?;
        let genres = server.genres().await?;
        assert_eq!(json!([genres[0], genres[2]]), json!(["Comedy", "Noir"]), "{batch}");
    }

    // TMDB's genres, on rows synced before the sync kept the server's
    let film = server.row("channels", "Alpha").await?;
    let mut info = with(
        film["info"].clone(),
        json!({"genre": "Comedy, Romance", "related_tmdb": []}),
    );
    info.as_object_mut().expect("the info").remove("media_server_genre");
    server.set("channels", "Alpha", Values::new().set("info", info)).await?;
    let series = server.row("series", "First Show").await?;
    let mut metadata = with(series["metadata"].clone(), json!({"tmdb_genre_checked": "Noir"}));
    metadata
        .as_object_mut()
        .expect("the metadata")
        .remove("media_server_genre");
    server
        .set(
            "series",
            "First Show",
            Values::new().set("genre", "Noir").set("metadata", metadata),
        )
        .await?;
    server
        .synced("four", &of_genre(json!(["Horror"]), json!(["Drama"])))
        .await?;
    assert_eq!(
        server.genres().await?,
        json!(["Comedy", "Comedy, Romance", "Noir", "Noir"])
    );
    Ok(())
}

#[laravel::test]
async fn a_new_genre_never_moves_a_movie_into_a_merged_group(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server
        .synced("one", &of_genre(json!(["Drama"]), json!(["Crime"])))
        .await?;
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "War")
                .set("name_internal", "War")
                .set("playlist_id", server.playlist_id().await?)
                .set("user_id", server.user_id)
                .set("type", "vod")
                .set("is_merged", true),
        )
        .await?;

    server
        .synced("two", &of_genre(json!(["War"]), json!(["Crime"])))
        .await?;

    assert_eq!(server.genres().await?, json!(["Drama", "Drama", "Crime", "Crime"]));
    Ok(())
}

// What the cleanup removes, and when it doesn't

#[laravel::test]
async fn removes_what_the_server_no_longer_lists(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    // The user's own movie, and an AIOStreams failover's
    for (name, column) in [("Mine", "is_custom"), ("Clone", "is_aio_failover_clone")] {
        db::table("channels")
            .insert(
                Values::new()
                    .set("name", name)
                    .set("title", name)
                    .set("is_vod", true)
                    .set("playlist_id", server.playlist_id().await?)
                    .set("user_id", server.user_id)
                    .set("import_batch_no", "zero")
                    .set(column, true),
            )
            .await?;
    }

    // Beta, Second Show and First Show's second episode are gone
    let changed = with(
        library(),
        json!({
            "movies": [movie("m1", "Alpha", "Drama")],
            "series": [show("s1", "First Show", "Crime")],
            "episodes": {"s1-1": [numbered("e11", "Pilot", 1)]},
        }),
    );
    let outcome = server.synced("two", &changed).await?;

    assert_eq!(
        server.titles().await?.map(|titles| titles.join(", ")),
        ["Alpha, Clone, Mine", "First Show", "Season 1", "Pilot"]
    );
    assert_eq!(server.table("groups", ["name"]).await?, json!([["Drama"]]));
    assert_eq!(server.table("categories", ["name"]).await?, json!([["Crime"]]));
    let stats = outcome.stats;
    assert_eq!(
        (
            stats.movies_removed,
            stats.groups_removed,
            stats.series_removed,
            stats.categories_removed
        ),
        (1, 1, 1, 1)
    );
    assert_eq!((stats.seasons_removed, stats.episodes_removed), (1, 3));
    Ok(())
}

#[laravel::test]
async fn keeps_a_category_with_series_in_it(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    // The user moved Second Show into Crime, whose own show the server drops
    let crime = server.row("categories", "Crime").await?["id"].as_i64();
    server
        .set("series", "Second Show", Values::new().set("category_id", crime))
        .await?;
    let changed = with(library(), json!({"series": [show("s2", "Second Show", "Sci-Fi")]}));

    let outcome = server.synced("two", &changed).await?;

    assert_eq!((outcome.stats.series_removed, outcome.stats.categories_removed), (1, 0));
    assert_eq!(
        server.row("series", "Second Show").await?["category_id"].as_i64(),
        crime
    );
    Ok(())
}

#[laravel::test]
async fn a_failed_library_listing_removes_nothing(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    let before = server.titles().await?;

    for (batch, part, message) in [
        (
            "two",
            "IncludeItemTypes=Movie",
            "Failed to fetch movies from the media server",
        ),
        (
            "three",
            "IncludeItemTypes=Series",
            "Failed to fetch series from the media server",
        ),
    ] {
        let failing = json!({"movies": [], "series": [], "fail": {part: [503, "busy"]}});
        let outcome = server.sync(batch, &failing).await?;
        let error = outcome.error.expect("the failed listing");
        assert!(error.starts_with(message), "{error}");
        assert_eq!(server.titles().await?, before);
    }
    Ok(())
}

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

#[laravel::test]
async fn a_server_out_of_reach_removes_nothing(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    let before = server.titles().await?;

    let outcome = server
        .sync("two", &json!({"fail": {"/System/Info/Public": [502, "bad gateway"]}}))
        .await?;

    let error = outcome.error.expect("the failed connection");
    assert!(error.starts_with("Connection failed: "), "{error}");
    assert_eq!(server.titles().await?, before);
    Ok(())
}

#[laravel::test]
async fn a_show_that_fails_keeps_every_series(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;

    // Second Show is gone, but First Show's episodes can't be read; Beta is gone too
    let failing = with(
        library(),
        json!({
            "movies": [movie("m1", "Alpha", "Drama")],
            "series": [show("s1", "First Show", "Crime")],
            "fail": {"/Shows/s1/Episodes": [500, "down"]},
        }),
    );
    let outcome = server.sync("two", &failing).await?;

    assert_eq!((outcome.error, outcome.stats.errors.len()), (None, 1));
    assert!(outcome.stats.errors[0].starts_with("Series 'First Show': Failed to fetch episodes"));
    assert_eq!(
        server.titles().await?.map(|titles| titles.join(", ")),
        // The movies synced, so theirs are cleaned up
        [
            "Alpha",
            "First Show, Second Show",
            "Season 1, Season 1",
            "End, Next, Pilot, Start"
        ]
    );
    Ok(())
}

#[laravel::test]
async fn a_movie_that_fails_keeps_every_movie(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    // A merged group takes no channels, so a movie new to it can't be saved
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "War")
                .set("name_internal", "War")
                .set("playlist_id", server.playlist_id().await?)
                .set("user_id", server.user_id)
                .set("type", "vod")
                .set("is_merged", true),
        )
        .await?;

    let failing = with(
        library(),
        json!({
            "movies": [movie("m1", "Alpha", "Drama"), movie("m3", "Gamma", "War")],
            "series": [show("s1", "First Show", "Crime")],
        }),
    );
    let outcome = server.sync("two", &failing).await?;

    assert_eq!((outcome.error, outcome.stats.movies_synced), (None, 1));
    assert!(outcome.stats.errors[0].starts_with("Movie 'Gamma': "));
    let [movies, series, ..] = server.titles().await?;
    // The series synced, so theirs are cleaned up
    assert_eq!(
        (movies.join(", "), series.join(", ")),
        ("Alpha, Beta".into(), "First Show".into())
    );
    Ok(())
}

#[laravel::test]
async fn leaves_a_type_it_no_longer_imports_alone(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    let before = server.titles().await?;

    server
        .configure(Values::new().set("import_movies", false).set("import_series", false))
        .await?;
    let outcome = server.synced("two", &json!({})).await?;

    assert_eq!((outcome.stats.movies_removed, outcome.stats.series_removed), (0, 0));
    assert_eq!(server.titles().await?, before);
    Ok(())
}

#[laravel::test]
async fn stops_once_its_integration_or_playlist_is_deleted(_app: Application) -> laravel::Result<()> {
    let server = server("emby", Values::new()).await?;
    server.synced("one", &library()).await?;
    let playlist_id = server.playlist_id().await?;
    let timezone = app_time::timezone(None);
    let counted = async || {
        db::table("channels")
            .filter(col("playlist_id").eq(playlist_id))
            .count()
            .await
    };

    // The server now lists one new movie, whose sync would remove the two others
    let feed = json!({"movies": [movie("m3", "Gamma", "Drama")]});
    let options = server_sync::start(server.integration_id, "two".into(), &timezone)
        .await?
        .expect("the sync started");
    let _http = client::fake().with("*", move |request: &Request| answer("emby", &feed, request));
    db::table("media_server_integrations")
        .filter(col("id").eq(server.integration_id))
        .delete()
        .await?;
    let outcome = server_sync::sync(&options, &timezone).await?;
    assert_eq!(
        (outcome.target_deleted, outcome.error, outcome.stats.movies_synced),
        (true, None, 0)
    );
    assert_eq!(counted().await?, 2);

    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .delete()
        .await?;
    let outcome = server_sync::sync(&options, &timezone).await?;
    assert_eq!((outcome.target_deleted, outcome.error), (true, None));
    assert_eq!(counted().await?, 0);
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
async fn imports_the_selected_plex_sections(_app: Application) -> laravel::Result<()> {
    let server = server("plex", Values::new()).await?;
    let outcome = server.synced("one", &plex_library()).await?;

    assert_eq!((outcome.stats.movies_synced, outcome.stats.episodes_synced), (2, 2));
    assert_eq!(
        server.titles().await?.map(|titles| titles.join(", ")),
        ["Alpha, Beta", "First Show", "Season 1", "Next, Pilot"]
    );
    let channel = server.row("channels", "Alpha").await?;
    assert_eq!(json!([channel["tmdb_id"], channel["imdb_id"]]), json!(["42", "tt44"]));
    let series = server.row("series", "First Show").await?;
    assert_eq!(
        json!([series["plot"], series["tvdb_id"]]),
        json!(["A series plot", "8"])
    );

    server
        .configure(selecting(
            json!(["1", "3"]),
            &[("1", "movies"), ("2", "movies"), ("3", "tvshows")],
        ))
        .await?;
    server.synced("two", &plex_library()).await?;
    let [movies, series, ..] = server.titles().await?;
    assert_eq!(
        (movies.join(", "), series.join(", ")),
        ("Alpha".into(), "First Show".into())
    );
    Ok(())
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

// Local media

#[laravel::test]
async fn syncs_folders_of_local_media(_app: Application) -> laravel::Result<()> {
    let folder = tempfile::tempdir()?;
    let write = |path: &str| -> laravel::Result<()> {
        let path = folder.path().join(path);
        std::fs::create_dir_all(path.parent().expect("a folder"))?;
        std::fs::write(path, b"video")?;
        Ok(())
    };
    for path in [
        "Films/Alpha (2020).mkv",
        "Films/Sub/Beta.2019.1080p.mp4",
        "Films/notes.txt",
        "Films/.hidden.mkv",
        "Shows/First Show (2018)/Season 1/First Show S01E01 - Pilot.mkv",
        "Shows/First Show (2018)/Season 2/First Show S02E03.mkv",
        // Without season folders, one season
        "Shows/Second Show/Second Show S01E05.mkv",
    ] {
        write(path)?;
    }
    let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
    let server = server(
        "local",
        Values::new().set(
            "local_media_paths",
            json!([
                {"path": path("Films"), "name": "My Films", "type": "movies"},
                {"path": path("Shows"), "name": "My Shows", "type": "tvshows"},
                {"path": path("Missing"), "name": "Missing", "type": "both"},
            ]),
        ),
    )
    .await?;

    server.synced("one", &json!({})).await?;

    assert_eq!(
        server
            .table(
                "channels",
                ["name", "year", "group", "container_extension", "last_metadata_fetch"]
            )
            .await?,
        json!([
            ["Alpha", "2020", "My Films", "mkv", null],
            ["Beta", "2019", "My Films", "mp4", null],
        ])
    );
    let url = server.row("channels", "Alpha").await?["url"]
        .as_str()
        .expect("a URL")
        .to_owned();
    assert!(
        url.contains(&format!("/local-media/{}/stream/", server.integration_id)),
        "{url}"
    );
    assert_eq!(
        server.table("series", ["name", "release_date", "genre"]).await?,
        json!([["First Show", "2018", "My Shows"], ["Second Show", null, "My Shows"]])
    );
    assert_eq!(
        server.table("episodes", ["title", "season", "episode_num"]).await?,
        json!([["Pilot", 1, 1], ["Episode 3", 2, 3], ["Episode 5", 1, 5]])
    );

    std::fs::remove_file(folder.path().join("Films/Alpha (2020).mkv"))?;
    std::fs::remove_dir_all(folder.path().join("Shows/First Show (2018)/Season 2"))?;
    let outcome = server.synced("two", &json!({})).await?;

    assert_eq!((outcome.stats.movies_removed, outcome.stats.seasons_removed), (1, 1));
    assert_eq!(
        server.titles().await?.map(|titles| titles.join(", ")),
        [
            "Beta",
            "First Show, Second Show",
            "Season 1, Season 1",
            "Episode 5, Pilot"
        ]
    );
    Ok(())
}

#[laravel::test]
async fn local_folders_out_of_reach_remove_nothing(_app: Application) -> laravel::Result<()> {
    let folder = tempfile::tempdir()?;
    let films = folder.path().join("Films");
    std::fs::create_dir(&films)?;
    std::fs::write(films.join("Alpha (2020).mkv"), b"video")?;
    let server = server(
        "local",
        Values::new().set(
            "local_media_paths",
            json!([{"path": films, "name": "Films", "type": "movies"}]),
        ),
    )
    .await?;
    server.synced("one", &json!({})).await?;

    std::fs::rename(&films, folder.path().join("Unmounted"))?;
    let outcome = server.sync("two", &json!({})).await?;

    let error = outcome.error.expect("the missing folder");
    assert!(error.starts_with("Connection failed: No valid paths found."), "{error}");
    assert_eq!(server.rows("channels").await?.len(), 1);
    Ok(())
}

/// Two movie folders and a TV folder of local media, and the integration over them.
async fn local_library() -> laravel::Result<(tempfile::TempDir, Server)> {
    let folder = tempfile::tempdir()?;
    for path in [
        "Films/Alpha (2020).mkv",
        "Films/Gone (2021).mkv",
        "Drive/Sub/Beta (2019).mkv",
        "Shows/First Show/Season 1/First Show S01E01 - Pilot.mkv",
    ] {
        let path = folder.path().join(path);
        std::fs::create_dir_all(path.parent().expect("a folder"))?;
        std::fs::write(path, b"video")?;
    }
    let paths: Vec<Value> = [("Films", "movies"), ("Drive", "movies"), ("Shows", "tvshows")]
        .iter()
        .map(|(name, kind)| json!({"path": folder.path().join(name), "name": name, "type": kind}))
        .collect();
    let server = server("local", Values::new().set("local_media_paths", json!(paths))).await?;
    server.synced("one", &json!({})).await?;
    Ok((folder, server))
}

#[laravel::test]
async fn a_local_drive_that_is_not_mounted_keeps_its_items(_app: Application) -> laravel::Result<()> {
    let (folder, server) = local_library().await?;
    let before = server.titles().await?;
    std::fs::remove_file(folder.path().join("Films/Gone (2021).mkv"))?;

    // Its folder is missing, or (as a mount point) empty
    for (batch, name, reason) in [
        ("two", "Drive", "it's missing"),
        ("three", "Drive", "it's empty"),
        ("four", "Shows", "it's missing"),
        ("five", "Shows", "it's empty"),
    ] {
        let path = folder.path().join(name);
        let aside = folder.path().join("Aside");
        std::fs::rename(&path, &aside)?;
        if reason == "it's empty" {
            std::fs::create_dir(&path)?;
        }
        let outcome = server.sync(batch, &json!({})).await?;

        let message = format!("Folder '{}' couldn't be listed: {reason}", path.display());
        assert_eq!(
            (outcome.error, outcome.stats.errors, outcome.unlisted),
            (None, vec![message.clone()], vec![message])
        );
        let [movies, series, seasons, episodes] = server.titles().await?;
        assert_eq!([&series, &seasons, &episodes], [&before[1], &before[2], &before[3]]);
        // The other type is still cleaned up: Gone goes with the first sync that reads every movie
        let expected = if name == "Drive" {
            "Alpha, Beta, Gone"
        } else {
            "Alpha, Beta"
        };
        assert_eq!(movies.join(", "), expected, "{batch}");

        if reason == "it's empty" {
            std::fs::remove_dir(&path)?;
        }
        std::fs::rename(&aside, &path)?;
    }
    Ok(())
}

#[laravel::test]
async fn a_local_folder_taken_out_of_the_settings_loses_its_items(_app: Application) -> laravel::Result<()> {
    let (folder, server) = local_library().await?;
    std::fs::remove_dir_all(folder.path().join("Drive"))?;
    // An empty folder nothing came from holds nothing back
    std::fs::create_dir(folder.path().join("New"))?;
    let paths = json!([
        {"path": folder.path().join("Films"), "name": "Films", "type": "movies"},
        {"path": folder.path().join("New"), "name": "New", "type": "both"},
        {"path": folder.path().join("Shows"), "name": "Shows", "type": "tvshows"},
    ]);
    server.configure(Values::new().set("local_media_paths", paths)).await?;

    let outcome = server.synced("two", &json!({})).await?;

    assert_eq!(outcome.stats.movies_removed, 1);
    assert_eq!(server.titles().await?[0].join(", "), "Alpha, Gone");
    Ok(())
}

#[cfg(unix)]
#[laravel::test]
async fn an_unreadable_local_folder_keeps_only_what_came_from_it(_app: Application) -> laravel::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let (folder, server) = local_library().await?;
    let mode = |path: &str, mode: u32| {
        std::fs::set_permissions(folder.path().join(path), std::fs::Permissions::from_mode(mode))
    };
    // As a drive's `lost+found` is
    std::fs::create_dir(folder.path().join("Films/lost+found"))?;
    mode("Films/lost+found", 0o000)?;
    if std::fs::read_dir(folder.path().join("Films/lost+found")).is_ok() {
        // root reads anything
        return Ok(());
    }
    std::fs::remove_file(folder.path().join("Films/Gone (2021).mkv"))?;

    let outcome = server.synced("two", &json!({})).await;
    mode("Drive/Sub", 0o000)?;
    let unreadable = server.sync("three", &json!({})).await;
    // Readable again whatever happened, for the folder to be removed
    mode("Films/lost+found", 0o755)?;
    mode("Drive/Sub", 0o755)?;

    assert_eq!(outcome?.stats.movies_removed, 1);
    assert_eq!(unreadable?.stats.errors.len(), 1);
    assert_eq!(server.titles().await?[0].join(", "), "Alpha, Beta");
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
async fn syncs_folders_of_a_webdav_server(_app: Application) -> laravel::Result<()> {
    let server = server("webdav", webdav_values()).await?;

    server.synced("one", &webdav_library()).await?;

    assert_eq!(
        server.table("channels", ["name", "year", "group"]).await?,
        json!([["Alpha", "2020", "My Films"], ["Beta", "2019", "My Films"]])
    );
    assert_eq!(
        server.table("episodes", ["title", "season", "episode_num"]).await?,
        json!([["Pilot", 1, 1], ["Next", 1, 2], ["Episode 5", 1, 5]])
    );

    // A movie, an episode and a show's folder are gone
    let mut changed = with(
        webdav_library(),
        json!({
            "/Films": ["Sub/"],
            "/Shows": ["First Show/"],
            "/Shows/First Show/Season 1": ["First Show S01E01 - Pilot.mkv"],
        }),
    );
    changed.as_object_mut().expect("the feed").remove("/Shows/Second Show");
    server.synced("two", &changed).await?;
    assert_eq!(
        server.titles().await?.map(|titles| titles.join(", ")),
        ["Beta", "First Show", "Season 1", "Pilot"]
    );
    Ok(())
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

#[laravel::test]
async fn a_webdav_library_folder_that_is_gone_keeps_its_items(_app: Application) -> laravel::Result<()> {
    let server = server("webdav", webdav_values()).await?;
    server.synced("one", &webdav_library()).await?;
    let before = server.titles().await?;

    // Not found, or (as a drive the server hasn't mounted) empty
    for (batch, path, entries) in [
        ("two", "/Shows", Value::Null),
        ("three", "/Shows", json!([])),
        ("four", "/Films", Value::Null),
        ("five", "/Films", json!([])),
    ] {
        let outcome = server
            .sync(batch, &with(webdav_library(), json!({path: entries})))
            .await?;
        assert_eq!(server.titles().await?, before, "{batch}");
        assert_eq!(
            (outcome.error, outcome.unlisted),
            (
                None,
                vec![format!("Folder '{path}' couldn't be listed: it's missing or empty")]
            )
        );
    }

    // Out of the settings, its items go; an empty folder nothing came from holds nothing back
    server
        .configure(Values::new().set(
            "local_media_paths",
            json!([
                {"path": "/Films", "name": "My Films", "type": "movies"},
                {"path": "/New", "name": "New", "type": "both"},
            ]),
        ))
        .await?;
    let outcome = server.synced("six", &webdav_library()).await?;
    assert_eq!(outcome.stats.series_removed, 2);
    assert_eq!(server.titles().await?[0], before[0]);
    Ok(())
}

#[laravel::test]
async fn reads_a_webdav_server_under_a_base_path(_app: Application) -> laravel::Result<()> {
    let server = server("webdav", webdav_values().set("webdav_base_path", "/remote.php/webdav")).await?;
    // The server lists its folders by their whole path
    let feed: Value = webdav_library()
        .as_object()
        .expect("the feed")
        .iter()
        .map(|(path, entries)| (format!("/remote.php/webdav{path}"), entries.clone()))
        .chain([("/remote.php/webdav".to_owned(), json!(["Films/", "Shows/"]))])
        .collect::<serde_json::Map<_, _>>()
        .into();

    let outcome = server.synced("one", &feed).await?;

    assert_eq!(outcome.unlisted, Vec::<String>::new());
    assert_eq!(
        server.titles().await?.map(|titles| titles.join(", ")),
        [
            "Alpha, Beta",
            "First Show, Second Show",
            "Season 1, Season 1",
            "Episode 5, Next, Pilot"
        ]
    );
    // Its folder is empty: kept, its items being under the base path too
    let outcome = server
        .sync("two", &with(feed, json!({"/remote.php/webdav/Films": []})))
        .await?;
    assert_eq!(outcome.unlisted.len(), 1);
    assert_eq!(server.rows("channels").await?.len(), 2);
    Ok(())
}

#[laravel::test]
async fn groups_the_torrent_folders_of_a_webdav_server(_app: Application) -> laravel::Result<()> {
    let server = server("webdav", webdav_values().set("use_torrent_parser", true)).await?;
    let feed = json!({
        "/Films": ["Alpha.2020.1080p.BluRay.x264-GRP.mkv", "Show.One.S01E01.1080p.mkv"],
        "/Shows": [
            "Show.One.S01E01.1080p.WEB-DL/", "Show.One.S01E02.1080p.WEB-DL/",
            "Pack.Show.S01.1080p.BluRay/", "Pack.Show.S02.1080p.BluRay/",
            "Lone.Film.2015.1080p/",
        ],
        "/Shows/Show.One.S01E01.1080p.WEB-DL": ["Show.One.S01E01.1080p.mkv", "info.nfo"],
        "/Shows/Show.One.S01E01.1080p.WEB-DL/info.nfo": "Title : The Beginning\n",
        "/Shows/Show.One.S01E02.1080p.WEB-DL": ["Show.One.S01E02.1080p.mkv"],
        "/Shows/Pack.Show.S01.1080p.BluRay": ["Pack.Show.S01E01.mkv", "sample.mkv"],
        "/Shows/Pack.Show.S02.1080p.BluRay": ["Pack.Show.S02E01.mkv"],
        "/Shows/Lone.Film.2015.1080p": ["Lone.Film.2015.mkv"],
    });

    server.synced("one", &feed).await?;

    assert_eq!(
        server.table("channels", ["name", "year"]).await?,
        json!([["Alpha", "2020"]])
    );
    let [_, mut series, seasons, _] = server.titles().await?;
    series.sort();
    assert_eq!((series.join(", "), seasons.len()), ("Pack Show, Show One".into(), 3));
    assert_eq!(
        server.table("episodes", ["title", "season", "episode_num"]).await?,
        json!([
            ["The Beginning", 1, 1],
            ["Episode 2", 1, 2],
            ["Episode 1", 1, 1],
            ["Episode 1", 2, 1]
        ])
    );
    Ok(())
}
