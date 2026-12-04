//! Network guides (`NetworkEpgController`, and a network playlist's own guide from
//! `EpgGenerateController::generateNetworkPlaylistEpg()`).

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;
use laravel::http::{HeaderValue, Request, Response, Streamed, header};
use laravel::routing::{Params, Router};

use super::response::editor;
use crate::network::epg::{Guide, GuideNetwork, networks};
use crate::playlist::output::Playlist;
use crate::playlist::output::epg::yesterday;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/network/{network}/epg.xml",
        |Params(network): Params<String>, request: Request| network_guide(network, false, request),
    );
    router.get(
        "/network/{network}/epg.xml.gz",
        |Params(network): Params<String>, request: Request| network_guide(network, true, request),
    );
}

async fn guide(request: &Request) -> laravel::Result<Guide> {
    let settings = GeneralSettings::load().await?;
    Ok(Guide {
        root_url: super::root_url(request),
        scheme_and_host: super::scheme_and_host(request),
        timezone: settings.timezone(),
    })
}

/// `show()` and `compressed()`: an enabled network's guide. A network that isn't found or
/// is disabled goes back to the editor, which renders its 404 page (as it does its error
/// for an id that isn't a number).
async fn network_guide(value: String, compressed: bool, request: Request) -> laravel::Result<Response> {
    // `Network::resolveRouteBinding()`: a uuid, else the id
    let is_uuid = value.len() == 36
        && value.char_indices().all(|(index, character)| match index {
            8 | 13 | 18 | 23 => character == '-',
            _ => character.is_ascii_hexdigit(),
        });
    let found = if is_uuid {
        let uuid = value.clone();
        networks(move |sql| {
            sql.push("\"uuid\" = ").text(uuid).push("::uuid limit 1");
        })
        .await?
    } else if let Some(id) = (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<i64>().ok())
        .flatten()
    {
        networks(move |sql| {
            sql.push("\"id\" = ").int(id).push(" limit 1");
        })
        .await?
    } else {
        return Ok(editor(&request));
    };
    let Some(network) = found.into_iter().next().filter(|network| network.enabled) else {
        return Ok(editor(&request));
    };

    let guide = guide(&request).await?;
    if compressed {
        // `generateXmltvForNetwork()`, gzipped whole: the programmes still on a day ago
        let since = yesterday(&guide.timezone)?;
        let xml = format!(
            "{}{}{}{}",
            guide.header(),
            guide.channel(&network),
            guide.recent_programmes(&network, since).await?,
            Guide::footer()
        );
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(xml.as_bytes())?;
        let mut response = Response::new(encoder.finish()?);
        set_headers(
            &mut response,
            "application/gzip",
            &format!("{}-epg.xml.gz", network.name),
        );
        return Ok(response);
    }

    let filename = format!("{}-epg.xml", network.name);
    let streamed = Streamed::channel(move |sender| async move {
        sender
            .send(format!("{}{}", guide.header(), guide.channel(&network)))
            .await?;
        guide
            .programmes(&network, |chunk| {
                let sender = sender.clone();
                async move { sender.send(chunk).await }
            })
            .await?;
        sender.send(Guide::footer()).await
    });
    let mut response = Response::new(streamed);
    set_headers(&mut response, "application/xml", &filename);
    Ok(response)
}

/// A network playlist's guide: its enabled networks' channels, then their schedules. It
/// isn't switched off with the playlist's XMLTV output.
pub(super) async fn playlist_guide(playlist: &Playlist, request: &Request) -> laravel::Result<Response> {
    let playlist_id = playlist.id;
    let found: Vec<GuideNetwork> = networks(move |sql| {
        sql.push("\"networks\".\"network_playlist_id\" = ")
            .int(playlist_id)
            .push(" and \"networks\".\"network_playlist_id\" is not null and \"enabled\" = ")
            .bool(true);
    })
    .await?;
    if found.is_empty() {
        let mut response = Response::new(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n<tv generator-info-name=\"M3U Editor Networks\">\n<!-- No networks assigned to this playlist -->\n</tv>",
        );
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"));
        return Ok(response);
    }

    let guide = guide(request).await?;
    let streamed = Streamed::channel(move |sender| async move {
        let mut head = guide.header();
        for network in &found {
            head.push_str(&guide.channel(network));
        }
        sender.send(head).await?;
        for network in &found {
            guide
                .programmes(network, |chunk| {
                    let sender = sender.clone();
                    async move { sender.send(chunk).await }
                })
                .await?;
        }
        sender.send(Guide::footer()).await
    });
    let mut response = Response::new(streamed);
    set_headers(&mut response, "application/xml", "epg.xml");
    Ok(response)
}

/// The guide headers: shown inline under the network's (unescaped) name.
fn set_headers(response: &mut Response, content_type: &'static str, filename: &str) {
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(value) = HeaderValue::from_bytes(format!("inline; filename=\"{filename}\"").as_bytes()) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store, must-revalidate"),
    );
}
