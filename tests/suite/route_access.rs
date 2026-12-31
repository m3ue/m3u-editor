//! Every route says who may use it (`app::http::access`), and one that doesn't refuses everyone.
//! What each kind of caller then reaches is checked by `access_matrix.rs`, `keyed_routes.rs` and
//! `cross_user_access.rs`.

use std::collections::BTreeSet;

use app::http::access::{self, OpenTo};
use laravel::db::{self, Values, col};
use laravel::http::{Method, client};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

use crate::access_matrix::{BY_ADDRESS, BY_PLAYLIST_ADDRESS};
use crate::cross_user_access::user;

const AUTHENTICATE: &str = "laravel::auth::middleware::Authenticate";
const KINDS: [&str; 2] = ["app::http::access::for_", "app::http::handlers::ui::gate::for_"];

/// The packages' routes, by their handlers, which have checks of their own (`keyed_routes.rs`).
const PACKAGES: [&str; 5] = [
    "laravel_fortify::",
    "laravel_horizon::",
    "laravel_openapi::",
    "laravel::broadcast::",
    "laravel::workflow::",
];

/// The routes anyone may call, without a login or an address they were given: think twice before
/// adding one.
const PUBLIC: [&str; 34] = [
    // Sign-in and pairing, before there's a login
    "GET /auth/oidc/callback",
    "GET /auth/oidc/redirect",
    "GET /pdt",
    "POST /api/device/code",
    "POST /api/device/token",
    // The apps' own files
    "GET /build/{*path}",
    "GET /lang/{file}",
    "GET /m3u-tv",
    "GET /m3u-tv/{*path}",
    // Logos of public addresses, and the logo repository once an admin publishes it
    "GET /logo-proxy/{encoded}",
    "GET /logo-proxy/{encoded}/{filename}",
    "GET /logo-repository",
    "GET /logo-repository/index.json",
    "GET /logo-repository/logos/{filename}",
    // The same answer whoever asks
    "GET /horizon",
    "GET /horizon/{*path}",
    "GET /playlist/v/{uuid}",
    "GET /playlist/v/{uuid}/{*path}",
    "GET /webhook/test",
    "POST /webhook/test",
    "GET /{uuid}/hdhr/lineup_status.json",
    "GET /{uuid}/hdhr/{username}/{password}/lineup_status.json",
    // The token API's 405s
    "GET /channel/bulk-set-failovers",
    "GET /channel/bulk-update",
    "GET /channel/check-availability",
    "GET /channel/toggle",
    "GET /channel/trigger-failover",
    "GET /custom-playlist/{uuid}/channels/{id}",
    "GET /custom-playlist/{uuid}/groups/{id}",
    "GET /group",
    "POST /proxy/status",
    "POST /proxy/streams/active",
    // The placeholder for a page the UI doesn't have, which sends a guest to sign in
    "GET /{page}/{record}",
    "GET /{page}/{record}/{*rest}",
];

struct Declared {
    method: Method,
    uri: String,
    handler: String,
    kinds: Vec<String>,
}

/// The editor's own routes, with each verb and who they say they're for.
fn declared(app: &Application) -> Vec<Declared> {
    app.routes()
        .iter()
        .filter(|route| !PACKAGES.iter().any(|package| route.handler.starts_with(package)))
        .flat_map(|route| {
            let kinds: Vec<String> = route
                .middleware
                .iter()
                .filter_map(|name| KINDS.iter().find_map(|kind| name.strip_prefix(kind)))
                .map(str::to_owned)
                .collect();
            route
                .methods
                .iter()
                .filter(|method| *method != "HEAD")
                .map(move |method| Declared {
                    method: method.parse().expect("a method"),
                    uri: route.uri.clone(),
                    handler: route.handler.clone(),
                    kinds: kinds.clone(),
                })
        })
        .collect()
}

fn of_kind(app: &Application, kind: &str) -> Vec<Declared> {
    let found: Vec<Declared> = declared(app)
        .into_iter()
        .filter(|route| route.kinds == [kind])
        .collect();
    assert!(!found.is_empty(), "no route is {kind}");
    found
}

/// `uri` with a number for each parameter.
fn filled(uri: &str) -> String {
    uri.split('/')
        .map(|part| if part.starts_with('{') { "1" } else { part })
        .collect::<Vec<_>>()
        .join("/")
}

#[laravel::test]
async fn every_route_says_who_may_use_it(app: Application) {
    let mut wrong = Vec::new();
    for route in declared(&app) {
        if route.kinds.len() != 1 {
            wrong.push(format!("{} {}: {:?}", route.method, route.uri, route.kinds));
        }
    }
    assert!(
        wrong.is_empty(),
        "not opened once, by `open_to` (src/http/access.rs): {wrong:#?}"
    );

    // Opened, so no longer refused; and a signed-in page has its guests sign in first
    for route in app.routes().iter() {
        let place = |name: &str| route.middleware.iter().position(|middleware| middleware == name);
        assert_eq!(place("app::http::access::refuse"), None, "{}", route.uri);
        let gate = route.middleware.iter().position(|name| name.starts_with(KINDS[1]));
        if let Some(gate) = gate {
            assert!(place(AUTHENTICATE).is_some_and(|at| at < gate), "{}", route.uri);
        }
    }
}

#[laravel::test]
async fn only_these_routes_are_open_to_anyone(app: Application) {
    let mut open = BTreeSet::new();
    for route in of_kind(&app, "anyone") {
        if route.handler.contains("::not_ported::") {
            let rest = route.uri.trim_start_matches('/').split_once('/').expect("a record").1;
            let rest = rest.replace("{record}/{page}", "{record}/{*rest}");
            open.insert(format!("{} /{{page}}/{rest}", route.method));
        } else {
            open.insert(format!("{} {}", route.method, route.uri));
        }
    }
    assert_eq!(open, PUBLIC.map(str::to_owned).into());

    let addressed: BTreeSet<String> = of_kind(&app, "an_address").into_iter().map(|route| route.uri).collect();
    let mut listed: BTreeSet<String> = BY_ADDRESS
        .iter()
        .chain(&BY_PLAYLIST_ADDRESS)
        .map(|uri| (*uri).to_owned())
        .collect();
    listed.insert("/schedules-direct/{epg}/image/{hash}".to_owned());
    assert_eq!(addressed, listed);
}

fn app_with_new_routes() -> Application {
    app::testing::configure()
        .with_routing(|routing, _| {
            routing.routes(|route| {
                access::closed(route).group(|route| {
                    route.get("/new/undeclared", async || "secret");
                    route.get("/new/public", async || "hello").open_to(access::public());
                    route.open_to(access::signed(&[])).group(|route| {
                        route.get("/new/signed", async || "secret");
                    });
                });
            });
        })
        .create()
}

#[laravel::test(app = app_with_new_routes)]
async fn a_route_that_doesnt_say_refuses_everyone(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", "Admin").await?;
    db::table("users")
        .filter(col("id").eq(admin.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    // `every_route_says_who_may_use_it` would name it
    let undeclared = declared(&app).into_iter().find(|route| route.uri == "/new/undeclared");
    assert!(undeclared.is_some_and(|route| route.kinds.is_empty()));
    app.get("/new/undeclared")
        .await
        .assert_status(403)
        .assert_dont_see("secret");
    app.get("/new/undeclared")
        .acting_as(&admin)
        .await
        .assert_status(403)
        .assert_dont_see("secret");
    app.get("/new/public").await.assert_ok().assert_see("hello");
    // Checked before the handler, which needn't
    app.get("/new/signed")
        .await
        .assert_status(403)
        .assert_dont_see("secret");
    app.get(app::support::url::signed_relative("/new/signed"))
        .await
        .assert_ok()
        .assert_see("secret");
    Ok(())
}

#[laravel::test]
async fn a_token_route_takes_no_one_without_a_token(app: Application) {
    let mut wrong = Vec::new();
    for route in of_kind(&app, "a_token") {
        let uri = filled(&route.uri);
        let status = app
            .request(route.method.clone(), &uri)
            .json(json!({}))
            .await
            .status()
            .as_u16();
        if status != 401 {
            wrong.push(format!("{} {uri}: {status}", route.method));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Whatever permissions they have.
#[laravel::test]
async fn an_admins_route_refuses_every_other_user(app: Application) -> laravel::Result<()> {
    let (_http, _queue) = (client::fake(), queue::fake());
    let user = user("user@example.com", "User").await?;
    let mut wrong = Vec::new();
    for route in of_kind(&app, "admins") {
        let uri = filled(&route.uri);
        let request = app.request(route.method.clone(), &uri).acting_as(&user);
        let status = request.json(json!({})).await.status().as_u16();
        if status != 403 {
            wrong.push(format!("{} {uri}: {status}", route.method));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}
