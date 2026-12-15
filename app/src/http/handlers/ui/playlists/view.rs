//! A playlist's view page (`ViewPlaylist`, and the Merged and Custom Playlists' views, all drawing
//! `PlaylistResource::infolist()`): its content counts (`PlaylistInfo`), its links
//! (`PlaylistM3uUrl`, `PlaylistEpgUrl`), its Xtream API login (`XtreamApiInfo`) and the guide
//! viewer (`EpgViewer`) over the playlist's channels.

use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use crate::http::handlers::ui::resource::{Action, Icon, Stat};
use crate::playlist::output::{self as playlist_output, Kind};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang};

#[derive(Page)]
#[page("playlists/Show")]
pub struct Show {
    title: String,
    actions: Vec<Action>,
    stats: Vec<Stat>,
    /// A source's proxy and provider tiles, on a row of their own below the counts.
    streaming: Vec<Stat>,
    /// Where the page polls `streaming` from, while it has any.
    streaming_url: Option<String>,
    links: Vec<PlaylistLink>,
    xtream: Option<XtreamLogin>,
    viewer: PlaylistViewer,
}

/// One of the playlist's output URLs.
#[typescript]
#[derive(Serialize)]
pub struct PlaylistLink {
    label: String,
    url: String,
}

/// What an Xtream API client signs in with.
#[typescript]
#[derive(Serialize)]
pub struct XtreamLogin {
    url: String,
    username: String,
    password: String,
}

/// The guide viewer over the playlist's channels (read only).
#[typescript]
#[derive(Serialize)]
pub struct PlaylistViewer {
    api_url: String,
    groups_api_url: Option<String>,
    channel_url: Option<String>,
}

/// A count tile: the total, with the enabled ones below it.
pub(super) fn count(label: &str, total: u64, enabled: Option<u64>, icon: Icon) -> Stat {
    Stat {
        label: lang::get(label),
        value: total.to_string(),
        description: enabled.map_or_else(String::new, |enabled| {
            lang::trans("Enabled: :count", &[("count", &enabled)])
        }),
        icon,
    }
}

/// The page for a playlist of this `kind`, with the counts and header actions its own page
/// gives.
pub(super) async fn render(
    kind: Kind,
    id: i64,
    title: String,
    stats: Vec<Stat>,
    streaming: Vec<Stat>,
    actions: Vec<Action>,
    request: &Request,
) -> laravel::Result<laravel::inertia::Page> {
    let output = playlist_output::find(kind, id).await?.or_abort(404)?;
    let now = app_time::now(&GeneralSettings::load().await?.timezone());
    let root = crate::http::base_url::root_url(request);
    let mut links = Vec::new();
    if let Some(urls) = playlist_output::urls::urls(&output, &root, now).await? {
        for (label, url) in [
            ("M3U URL", urls.m3u),
            ("EPG URL", urls.epg),
            ("EPG URL (Gzip)", Some(urls.epg_zip)),
            ("HDHomeRun URL", urls.hdhr),
        ] {
            if let Some(url) = url {
                links.push(PlaylistLink {
                    label: lang::get(label),
                    url,
                });
            }
        }
    }
    let login = match playlist_output::auth::output_credentials(&output, now).await? {
        Some(login) => Some(login),
        None => playlist_output::auth::default_credentials(&output),
    };
    let xtream = login.map(|login| XtreamLogin {
        url: root.trim_end_matches('/').to_owned(),
        username: login.username,
        password: login.password,
    });
    Ok(Show {
        title,
        actions,
        stats,
        streaming_url: (!streaming.is_empty())
            .then(|| format!("{}/streaming", request.uri().path().trim_end_matches('/'))),
        streaming,
        links,
        xtream,
        viewer: PlaylistViewer {
            api_url: format!("/api/epg/playlist/{}/data", output.uuid),
            groups_api_url: Some(format!("/api/epg/playlist/{}/groups", output.uuid)),
            channel_url: None,
        },
    }
    .render())
}
