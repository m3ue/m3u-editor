//! The routes that open to something other than a playlist's login: an address signed for one
//! file, the proxy's own token, or an admin's session. `access_matrix.rs` checks that they refuse
//! every login; here each opens to its own key and to nothing close to it.
//!
//! The routes come from the router, so a new one under these addresses is checked too, and a
//! signed one this file can't address fails.

use app::models::User;
use app::support::url::signed_relative;
use laravel::db::{self, Values, col};
use laravel::http::{Method, client};
use laravel::testing::prelude::*;
use laravel::{broadcast, queue};
use serde_json::json;

use crate::cross_user_access::{GLOBAL, unpermitted, user};

const SIGNED: [&str; 6] = [
    "/dvr/signed/",
    "/local-media/",
    "/webdav-media/",
    "/media-server/",
    "/aiostreams-media/",
    "/_workflow/resume",
];
/// The artwork made of a channel's logo.
const ARTWORK: &str = "/dvr/artwork/{kind}/{logo}.jpg";
const PROXYS: [&str; 2] = ["/api/m3u-proxy/", "/api/dvr/callback"];

/// The routes under these addresses, with each verb.
fn routes(app: &Application, under: &[&str]) -> Vec<(Method, String)> {
    let found: Vec<(Method, String)> = app
        .routes()
        .iter()
        // The placeholder for a page the UI doesn't have
        .filter(|route| !route.handler.contains("::not_ported::"))
        .filter(|route| under.iter().any(|prefix| route.uri.starts_with(prefix)))
        .flat_map(|route| {
            let methods = route.methods.iter().filter(|method| *method != "HEAD");
            methods.filter_map(|method| Some((method.parse().ok()?, route.uri.clone())))
        })
        .collect();
    for prefix in under {
        assert!(
            found.iter().any(|(_, uri)| uri.starts_with(prefix)),
            "no route under {prefix}"
        );
    }
    found
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn admin(email: &str) -> laravel::Result<User> {
    let admin = user(email, "Admin").await?;
    db::table("users")
        .filter(col("id").eq(admin.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    User::query()
        .filter(col("id").eq(admin.id))
        .first()
        .await?
        .or_abort(404)
}

/// Two of everything a signed address can name, whose addresses `paths` gives.
struct Files {
    folder: std::path::PathBuf,
    media: Vec<String>,
    finished: Vec<String>,
    running: Vec<String>,
    local: i64,
    webdav: i64,
    emby: i64,
    aio: i64,
    movies: Vec<i64>,
}

impl Files {
    async fn new() -> laravel::Result<Self> {
        let owner = admin("owner@example.com").await?.id;
        let root = app::support::storage::disk_root("dvr").or_abort(500)?;
        let name = format!("keyed-routes-{}", laravel::str::uuid());
        let folder = root.join(&name);
        std::fs::create_dir_all(&folder)?;
        let playlist = insert(
            "playlists",
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner),
        )
        .await?;
        let setting = insert(
            "dvr_settings",
            Values::new()
                .set("playlist_id", playlist)
                .set("user_id", owner)
                .set("enabled", true),
        )
        .await?;
        let server = |kind: &'static str| {
            let values = Values::new()
                .set("name", kind)
                .set("type", kind)
                .set("host", "media.test")
                .set("port", 8096)
                .set("api_key", "key")
                .set("local_media_paths", json!([{"path": folder.to_string_lossy()}]))
                .set("user_id", owner);
            insert("media_server_integrations", values)
        };
        let (local, webdav, emby, aio) = (
            server("local").await?,
            server("webdav").await?,
            server("emby").await?,
            server("aiostreams").await?,
        );
        let (mut media, mut finished, mut running, mut movies) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for file in ["first.ts", "second.ts"] {
            let path = folder.join(file);
            std::fs::write(&path, file)?;
            media.push(app::support::hash::base64_encode(path.to_string_lossy().as_bytes()));
            for (status, kept) in [("completed", &mut finished), ("recording", &mut running)] {
                let uuid = laravel::str::uuid().to_string();
                insert(
                    "dvr_recordings",
                    Values::new()
                        .set("uuid", uuid.as_str())
                        .set("user_id", owner)
                        .set("dvr_setting_id", setting)
                        .set("title", file)
                        .set("status", status)
                        .set("proxy_network_id", (status == "recording").then(|| uuid.clone()))
                        .set("file_path", format!("{name}/{file}"))
                        .set("scheduled_start", laravel::now())
                        .set("scheduled_end", laravel::now()),
                )
                .await?;
                kept.push(uuid);
            }
            movies.push(
                insert(
                    "channels",
                    Values::new()
                        .set("title", file)
                        .set("name", file)
                        .set("is_vod", true)
                        .set("user_id", owner)
                        .set("playlist_id", playlist)
                        .set("aio_integration_id", aio)
                        .set(
                            "movie_data",
                            json!({"aiostreams": {"resolved_url": format!("http://8.8.8.8/{file}")}}),
                        ),
                )
                .await?,
            );
        }
        Ok(Self {
            folder,
            media,
            finished,
            running,
            local,
            webdav,
            emby,
            aio,
            movies,
        })
    }

    /// The unsigned addresses of a route's two files, or `None` for a route this file doesn't
    /// know.
    fn paths(&self, uri: &str) -> Option<[String; 2]> {
        let Self {
            local,
            webdav,
            emby,
            aio,
            ..
        } = self;
        Some([0, 1].map(|at| {
            let encoded = app::support::url::rawurlencode(&self.media[at]);
            Some(match uri {
                "/dvr/signed/{file}" => format!("/dvr/signed/{}.ts", self.finished[at]),
                "/dvr/signed/{uuid}/live.m3u8" => format!("/dvr/signed/{}/live.m3u8", self.running[at]),
                "/local-media/{integration}/stream/{item}" => format!("/local-media/{local}/stream/{encoded}?v=1"),
                "/webdav-media/{integration}/stream/{item}" => format!("/webdav-media/{webdav}/stream/{encoded}?v=1"),
                "/media-server/{integration}/stream/{segment}" => format!("/media-server/{emby}/stream/{at}.mkv?v=1"),
                "/media-server/{integration}/image/{item}" => format!("/media-server/{emby}/image/{at}?v=1"),
                "/media-server/{integration}/image/{item}/{kind}" => {
                    format!("/media-server/{emby}/image/{at}/Primary?v=1")
                }
                "/aiostreams-media/{integration}/{kind}/{item}/stream" => {
                    format!("/aiostreams-media/{aio}/channel/{}/stream?v=1", self.movies[at])
                }
                ARTWORK => {
                    let logo = app::support::hash::base64_encode(format!("http://8.8.8.8/{at}.png").as_bytes());
                    format!("/dvr/artwork/poster/{}.jpg", logo.trim_end_matches('='))
                }
                _ => return None,
            })
        }))
        .and_then(|[first, second]| Some([first?, second?]))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn joined(path: &str, query: &str) -> String {
    format!("{path}{}{query}", if path.contains('?') { '&' } else { '?' })
}

#[laravel::test]
async fn a_signed_address_opens_only_its_own_file(app: Application) -> laravel::Result<()> {
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
    let _http = client::fake()
        .with(
            "*/live.m3u8",
            client::response().body("#EXTM3U\n#EXTINF:6,\nlive000001.ts\n"),
        )
        .with(
            "*/Images/*",
            client::response().header("Content-Type", "image/png").body(png),
        )
        .with("*", client::response().header("Content-Length", "5").body("media"));
    let files = Files::new().await?;
    let mut wrong = Vec::new();
    // `/dvr/{username}/{password}/{file}` leaves these to it
    let artwork = [(Method::GET, ARTWORK.to_owned())];
    for (method, uri) in routes(&app, &SIGNED).into_iter().chain(artwork) {
        // The framework's own, which no job here waits on
        if uri == "/_workflow/resume" {
            let refused = app.request(method.clone(), &uri).await.status().as_u16();
            assert!((400..500).contains(&refused), "{method} {uri} -> {refused}");
            continue;
        }
        let [first, second] = files.paths(&uri).unwrap_or_else(|| panic!("no address for {uri}"));
        let (signed, others) = (signed_relative(&first), signed_relative(&second));
        let signature = |url: &str| url.rsplit_once("signature=").expect("a signature").1.to_owned();
        let (own, other) = (signature(&signed), signature(&others));
        let mut flipped = own.clone();
        flipped.replace_range(..1, if own.starts_with('0') { "1" } else { "0" });

        let status = app.get(&signed).await.status().as_u16();
        if status >= 400 {
            wrong.push(format!("{uri} refuses its own signature: {status}"));
        }
        let mut near = vec![
            ("no signature", first.clone()),
            ("an empty signature", joined(&first, "signature=")),
            (
                "another file's signature",
                joined(&first, &format!("signature={other}")),
            ),
            (
                "its signature on another file",
                joined(&second, &format!("signature={own}")),
            ),
            ("a changed signature", joined(&first, &format!("signature={flipped}"))),
            ("something added", format!("{signed}&static=true")),
            (
                "an expired signature",
                signed_relative(&joined(&first, "expires=1000000000")),
            ),
            (
                "an expiry added",
                format!("{}&signature={own}", joined(&first, "expires=9999999999")),
            ),
        ];
        if first.contains("?v=1") {
            // Raised to end every address handed out before
            near.push(("an old version", signed_relative(&first.replace("?v=1", "?v=0"))));
        }
        for (what, url) in near {
            let status = app.get(&url).await.status().as_u16();
            if status != 403 {
                wrong.push(format!("{uri} takes {what}: {status}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}

fn app_with_proxy_token() -> Application {
    app::testing::configure()
        .with_env("M3U_PROXY_TOKEN", "proxy-token")
        .create()
}

#[laravel::test(app = app_with_proxy_token)]
async fn a_callback_takes_only_the_proxys_token(app: Application) -> laravel::Result<()> {
    let (_http, _queue, _broadcasts) = (client::fake(), queue::fake(), broadcast::fake());
    let owner = admin("owner@example.com").await?;
    for (method, uri) in routes(&app, &PROXYS) {
        let call = || app.request(method.clone(), &uri).json(json!({}));
        let query = |token: &str| {
            app.request(method.clone(), format!("{uri}?api_token={token}"))
                .json(json!({}))
        };
        for (what, request) in [
            ("no token", call()),
            ("an empty token", call().header("X-API-Token", "")),
            ("a wrong token", call().header("X-API-Token", "proxy-tokem")),
            ("part of the token", call().header("X-API-Token", "proxy")),
            ("more than the token", call().header("X-API-Token", "proxy-token-")),
            ("a wrong token in its address", query("other")),
            (
                "the token in its body",
                app.request(method.clone(), &uri)
                    .json(json!({"api_token": "proxy-token"})),
            ),
            ("the token as a bearer's", call().token("proxy-token")),
            ("an admin's session", call().acting_as(&owner)),
        ] {
            assert_eq!(request.await.status().as_u16(), 401, "{uri} takes {what}");
        }
        for request in [call().header("X-API-Token", "proxy-token"), query("proxy-token")] {
            assert_ne!(request.await.status().as_u16(), 401, "{uri} refuses the proxy's token");
        }
    }
    Ok(())
}

/// Without a token to check there's nothing to tell the proxy by, so nobody gets in.
#[laravel::test]
async fn no_callback_is_taken_without_a_token_set(app: Application) -> laravel::Result<()> {
    for (method, uri) in routes(&app, &PROXYS) {
        for token in ["", "proxy-token", "(empty)", "null"] {
            app.request(method.clone(), &uri)
                .header("X-API-Token", token)
                .json(json!({}))
                .await
                .assert_status(401);
        }
    }
    Ok(())
}

#[laravel::test]
async fn an_admins_pages_refuse_everyone_else(app: Application) -> laravel::Result<()> {
    let (_http, _queue) = (client::fake(), queue::fake());
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "show_api_docs")
                    .set("payload", json!(true)),
            ],
            ["group", "name"],
            ["payload"],
        )
        .await?;
    let admin = admin("admin@example.com").await?;
    // One with every permission there is, and one with none
    let member = user("member@example.com", "Member").await?;
    let nobody = unpermitted("nobody@example.com").await?;
    let mut open = Vec::new();
    let mut wrong = Vec::new();
    let pages: Vec<&str> = GLOBAL.into_iter().chain(["/docs/api"]).collect();
    for (method, uri) in routes(&app, &pages) {
        let path = uri
            .split('/')
            .map(|part| if part.starts_with('{') { "1" } else { part })
            .collect::<Vec<_>>()
            .join("/");
        let call = || {
            let request = app.request(method.clone(), &path).header("Accept", "application/json");
            if method == Method::GET {
                request
            } else {
                request.json(json!({"keys": ["1"], "ids": ["1"]}))
            }
        };
        let out = call().await.status().as_u16();
        if ![401, 403].contains(&out) {
            open.push(format!("{method} {uri} -> {out} signed out"));
        }
        for user in [&member, &nobody] {
            let status = call().acting_as(user).await.status().as_u16();
            if status != 403 {
                open.push(format!("{method} {uri} -> {status} for {}", user.email));
            }
        }
        // Reads alone: the rest would make backups, install plugins and so on
        if method == Method::GET {
            let status = call().acting_as(&admin).await.status().as_u16();
            // The Job Monitor replaced Horizon's dashboard, which opens to nobody in production
            let nobodys = uri.starts_with("/laravel-horizon");
            if [401, 403].contains(&status) != nobodys {
                wrong.push(format!("{uri} -> {status}"));
            }
        }
    }
    assert!(open.is_empty(), "{open:#?}");
    assert!(wrong.is_empty(), "for an admin: {wrong:#?}");
    Ok(())
}

fn app_with_reverb() -> Application {
    app::testing::configure()
        // The tests' is `discard`, which authorizes nothing
        .with_env("BROADCAST_CONNECTION", "")
        .with_env("REVERB_APP_ID", "editor")
        .with_env("REVERB_APP_SECRET", "secret")
        .create()
}

#[laravel::test(app = app_with_reverb)]
async fn a_user_listens_only_to_their_own_channels(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", "Alice").await?;
    let bob = user("bob@example.com", "Bob").await?;
    let admin = admin("admin@example.com").await?;
    let join = |channel: String| {
        app.post("/broadcasting/auth")
            .header("Accept", "application/json")
            .json(json!({"socket_id": "123.456", "channel_name": channel}))
    };
    for kind in ["App.Models.User", "arr-queue"] {
        let hers = format!("private-{kind}.{}", alice.id);
        join(hers.clone()).acting_as(&alice).await.assert_ok();
        for other in [&bob, &admin] {
            join(hers.clone()).acting_as(other).await.assert_forbidden();
        }
        assert!([401, 403].contains(&join(hers).await.status().as_u16()));
    }
    // The TV app's have their own route, and nothing else is a channel
    for channel in ["private-tv.playlist.1", "private-anything"] {
        join(channel.to_owned()).acting_as(&alice).await.assert_forbidden();
    }
    Ok(())
}
