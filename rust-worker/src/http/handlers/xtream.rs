//! The Xtream Codes API routes (`XtreamApiController`): `/player_api.php` and `/get.php`
//! (GET or POST), and `/xmltv.php`.

use laravel::http::{Method, header};
use laravel::prelude::*;

use crate::http::input::Input;
use crate::http::response::php_json;
use crate::xtream::{self, Incoming, Outcome, Reply};

pub(super) fn routes(router: &mut Router) {
    router.on(&[Method::GET, Method::POST], "/player_api.php", player_api);
    router.on(&[Method::GET, Method::POST], "/get.php", player_api);
    router.get("/xmltv.php", guide);
}

/// The request's input, as `$request->input()` reads it.
pub(super) fn input(request: &Request) -> Input {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = request.content().map(|body| body.to_vec()).unwrap_or_default();
    let is_read = matches!(*request.method(), Method::GET | Method::HEAD);
    Input::new(
        request.uri().query().unwrap_or(""),
        content_type.as_deref(),
        &body,
        is_read,
    )
}

async fn player_api(request: Request) -> laravel::Result<Response> {
    let incoming = Incoming {
        input: input(&request),
        root_url: crate::http::root_url(&request),
    };
    match xtream::handle(incoming).await? {
        Outcome::Reply(reply) => Ok(reply_response(reply)),
        Outcome::Response(response) => Ok(response),
        Outcome::M3u(uuid) => super::playlist::m3u_playlist(Params(uuid), request).await,
    }
}

/// `epg()`: the authenticated playlist's guide.
async fn guide(request: Request) -> laravel::Result<Response> {
    match xtream::guide_login(&input(&request)).await? {
        Ok(uuid) => super::epg::guide(uuid, false, request).await,
        Err(reply) => Ok(reply_response(reply)),
    }
}

pub(super) use crate::http::response::pretty_json;

/// A reply as `response()->json()` sends it.
pub(super) fn reply_response(reply: Reply) -> Response {
    let mut response = if reply.pretty {
        pretty_json(reply.status, &reply.body)
    } else {
        php_json(reply.status, &reply.body)
    };
    for (name, value) in reply.headers {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            header::HeaderValue::from_str(&value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}
