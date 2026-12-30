//! Network guides (`NetworkEpgController`, and a network playlist's own guide from
//! `EpgGenerateController::generateNetworkPlaylistEpg()`).

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;
use laravel::db::col;
use laravel::http::{HeaderValue, Streamed, header};
use laravel::prelude::*;
use laravel::str::Uuid;

use crate::http::exceptions;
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
        root_url: crate::http::root_url(request),
        scheme_and_host: crate::http::scheme_and_host(request),
        timezone: settings.timezone(),
    })
}

/// The UUID a `/network/{network}` path names (`Network::resolveRouteBinding()`). These routes
/// have no auth, so the unguessable UUID is all that gates them: a sequential id never names a
/// network (`None` is [`binding_missed`]).
pub(super) fn route_uuid(value: &str) -> Option<Uuid> {
    // The parser reads a UUID's other forms too (no dashes, in braces), which no link has
    (value.len() == 36).then(|| Uuid::try_parse(value).ok()).flatten()
}

/// `Network::resolveRouteBinding()` finding nothing: a uuid's `firstOrFail()`, else a 404 that
/// names what isn't a uuid.
pub(super) fn binding_missed(request: &Request, value: &str) -> Response {
    let named: &[&str] = if route_uuid(value).is_some() { &[] } else { &[value] };
    exceptions::model_not_found(request, "Network", named)
}

/// `show()` and `compressed()`: an enabled network's guide.
async fn network_guide(value: String, compressed: bool, request: Request) -> laravel::Result<Response> {
    let found = match route_uuid(&value) {
        Some(uuid) => networks(col("uuid").eq(uuid)).await?.into_iter().next(),
        None => None,
    };
    let Some(network) = found else {
        return Ok(binding_missed(&request, &value));
    };
    if !network.enabled {
        return Ok(exceptions::abort(&request, 404, "Network is disabled"));
    }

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
    let found: Vec<GuideNetwork> = networks(
        col("networks.network_playlist_id").eq(playlist_id)
            & col("networks.network_playlist_id").is_not_null()
            & col("enabled").eq(true),
    )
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
