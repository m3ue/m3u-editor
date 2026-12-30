//! `DispatcharrController`: the Dispatcharr-compatible API clients built against Dispatcharr
//! (the emby-xtream plugin) use, authenticated with a Playlist login traded for HS256 JWTs
//! (`DispatcharrAuthMiddleware`, lcobucci/jwt signed with the app key).

use hmac::{Hmac, KeyInit, Mac};
use laravel::crypt;
use laravel::db::{self, col};
use laravel::http::HeaderValue;
use laravel::prelude::*;
use serde_json::{Map, Value, json};
use sha2::Sha256;

use crate::http::exceptions;
use crate::http::response::php_json;
use crate::playlist::output::channels;
use crate::playlist::output::{self, Kind, Playlist, alias, numbering};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, hash, json as php};
use crate::xtream::login::{self, Login};

/// Access token lifetime: 1 hour.
const ACCESS_TTL: i64 = 3600;
/// Refresh token lifetime: 7 days.
const REFRESH_TTL: i64 = 604_800;
/// The claims the token builder sets itself, which a payload's own copies never override.
const REGISTERED_CLAIMS: [&str; 7] = ["iss", "sub", "aud", "exp", "nbf", "iat", "jti"];

pub(super) fn routes(router: &mut Router) {
    // The router matches with or without a trailing slash, as Laravel does (Dispatcharr's
    // clients send one)
    router.post("/api/accounts/token", token);
    router.post("/api/accounts/token/refresh", refresh);
    router.get("/api/channels/profiles", profiles);
    router.get("/api/channels/channels", channel_list);
    router.get(
        "/api/vod/movies/{stream_id}",
        |Params(stream_id): Params<String>, request: Request| movie_detail(request, stream_id),
    );
    router.get(
        "/api/vod/movies/{stream_id}/providers",
        |Params(stream_id): Params<String>, request: Request| movie_providers(request, stream_id),
    );
}

fn detail(status: u16, message: &str) -> Response {
    php_json(status, &json!({ "detail": message }))
}

/// `login()`: a Playlist login (as the Xtream API takes it) traded for an access and a
/// refresh token.
async fn token(request: Request) -> laravel::Result<Response> {
    let input = super::xtream::input(&request);
    let rules = [("username", "required|string"), ("password", "required|string")];
    if let Err(errors) = crate::http::validation::check(input.all(), &rules, 0).await? {
        return Ok(errors.response(&request));
    }
    let (Some(Value::String(username)), Some(Value::String(password))) = (input.get("username"), input.get("password"))
    else {
        return Ok(exceptions::server_error(&request));
    };
    match current_login(username, password).await? {
        Some(login) => token_pair(&request, &login),
        None => Ok(detail(401, "No active account found with the given credentials")),
    }
}

/// `refresh()`: a valid, unexpired refresh token traded for a new pair, while the login it was
/// given for still works (one from before tokens carried their login takes a new login).
async fn refresh(request: Request) -> laravel::Result<Response> {
    let input = super::xtream::input(&request);
    if let Err(errors) = crate::http::validation::check(input.all(), &[("refresh", "required|string")], 0).await? {
        return Ok(errors.response(&request));
    }
    let Some(Value::String(refresh)) = input.get("refresh") else {
        return Ok(exceptions::server_error(&request));
    };
    let login = match verify_token(refresh)
        .filter(|payload| is_refresh(payload) && !expired(payload))
        .and_then(|payload| carried_login(&payload))
    {
        Some((username, password)) => current_login(&username, &password).await?,
        None => None,
    };
    match login {
        Some(login) => token_pair(&request, &login),
        None => Ok(detail(401, "Token is invalid or expired")),
    }
}

async fn current_login(username: &str, password: &str) -> laravel::Result<Option<Login>> {
    let timezone = GeneralSettings::load().await?.timezone();
    login::credentials(username, password, app_time::now(&timezone)).await
}

/// The login a refresh token carries in its `login` claim, encrypted with the app key.
fn carried_login(payload: &Map<String, Value>) -> Option<(String, String)> {
    let login = crypt::decrypt_string(payload.get("login")?.as_str()?).ok()?;
    serde_json::from_str(&login).ok()
}

fn is_refresh(payload: &Map<String, Value>) -> bool {
    payload.get("type").and_then(Value::as_str) == Some("refresh")
}

fn token_pair(request: &Request, login: &Login) -> laravel::Result<Response> {
    let mut payload = Map::new();
    payload.insert("playlist_id".into(), Value::from(login.playlist.id));
    payload.insert("playlist_type".into(), Value::from(class_name(login.playlist.kind)));
    payload.insert("user_id".into(), Value::from(login.playlist.user_id));
    let carried = serde_json::to_string(&(&login.username, &login.password))?;
    let mut refresh_payload = payload.clone();
    refresh_payload.insert("type".into(), Value::from("refresh"));
    refresh_payload.insert("login".into(), Value::from(crypt::encrypt_string(&carried)?));
    Ok(
        match (
            create_token(&payload, ACCESS_TTL),
            create_token(&refresh_payload, REFRESH_TTL),
        ) {
            (Some(access), Some(refresh)) => php_json(200, &json!({ "access": access, "refresh": refresh })),
            // The signer rejects an app key shorter than 256 bits: the editor's 500
            _ => exceptions::server_error(request),
        },
    )
}

/// `get_class($playlist)`.
pub(super) fn class_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Standard => "App\\Models\\Playlist",
        Kind::Custom => "App\\Models\\CustomPlaylist",
        Kind::Merged => "App\\Models\\MergedPlaylist",
        Kind::Alias => "App\\Models\\PlaylistAlias",
    }
}

/// `($payload['exp'] ?? 0) < time()`, on the real clock as PHP's `time()` is.
fn expired(payload: &Map<String, Value>) -> bool {
    let exp = payload.get("exp").map_or(0, php::int);
    exp < laravel::time::Timestamp::now().as_second()
}

/// `resolvePlaylistFromPayload()`.
pub(super) async fn payload_playlist(payload: &Map<String, Value>) -> laravel::Result<Option<Playlist>> {
    let kind = match payload.get("playlist_type").and_then(Value::as_str) {
        Some("App\\Models\\Playlist") => Kind::Standard,
        Some("App\\Models\\CustomPlaylist") => Kind::Custom,
        Some("App\\Models\\MergedPlaylist") => Kind::Merged,
        Some("App\\Models\\PlaylistAlias") => Kind::Alias,
        _ => return Ok(None),
    };
    let id = payload.get("playlist_id").map_or(0, php::int);
    output::find(kind, id).await
}

/// `Request::bearerToken()`.
pub(super) fn bearer_token(request: &Request) -> Option<String> {
    let header = request.header("authorization").unwrap_or("");
    let position = header.to_ascii_lowercase().rfind("bearer ")?;
    let token = &header[position + 7..];
    let token = token.split_once(',').map_or(token, |(first, _)| first);
    (!token.is_empty()).then(|| token.to_owned())
}

/// `DispatcharrAuthMiddleware::handle()` then `resolvePlaylist()`: the token's playlist, or
/// the response refusing the request.
async fn authenticated(request: &Request) -> laravel::Result<Result<Option<Playlist>, Response>> {
    let Some(bearer) = bearer_token(request) else {
        return Ok(Err(detail(401, "Authentication credentials were not provided.")));
    };
    let Some(payload) = verify_token(&bearer).filter(|payload| !is_refresh(payload)) else {
        return Ok(Err(detail(401, "Given token not valid for any token type.")));
    };
    if expired(&payload) {
        return Ok(Err(detail(401, "Token has expired.")));
    }
    Ok(Ok(payload_playlist(&payload).await?))
}

/// The token's playlist, the refusal, or `Playlist not found`.
macro_rules! playlist_or_respond {
    ($request:expr) => {
        match authenticated(&$request).await? {
            Ok(Some(playlist)) => playlist,
            Ok(None) => return Ok(detail(404, "Playlist not found")),
            Err(response) => return Ok(response),
        }
    };
}

/// `profiles()`: the playlist's live groups (a custom playlist's tags) with their enabled
/// live channel ids.
async fn profiles(request: Request) -> laravel::Result<Response> {
    let playlist = playlist_or_respond!(request);
    let custom = match (&playlist.kind, &playlist.alias) {
        (Kind::Custom, _) => Some((playlist.id, playlist.uuid.clone())),
        (Kind::Alias, Some(alias)) => alias
            .custom_playlist_id
            .map(|id| (id, alias.custom_playlist_uuid.clone().unwrap_or_default())),
        _ => None,
    };
    if let Some((custom_playlist_id, tag_type)) = custom {
        return custom_profiles(&playlist, custom_playlist_id, &tag_type).await;
    }

    // `$playlist->groups()`: a standard playlist's own, a merged playlist's sources' (an
    // alias of one limited to the groups it allows)
    let groups = db::table("groups").select(["groups.id", "groups.name"]);
    let owned = match (&playlist.kind, &playlist.alias) {
        (Kind::Standard, _) => {
            groups.filter(col("groups.playlist_id").eq(playlist.id) & col("groups.playlist_id").is_not_null())
        }
        (Kind::Alias, Some(alias)) if alias.playlist_id.is_some() => groups.filter(
            col("groups.playlist_id").eq(alias.playlist_id.unwrap_or(0)) & col("groups.playlist_id").is_not_null(),
        ),
        (Kind::Merged, _) | (Kind::Alias, Some(_)) => {
            let merged_id = playlist
                .alias
                .as_ref()
                .and_then(|alias| alias.merged_playlist_id)
                .unwrap_or(playlist.id);
            groups
                .join(
                    "merged_playlist_playlist",
                    col("merged_playlist_playlist.playlist_id").eq(col("groups.playlist_id")),
                )
                .filter(col("merged_playlist_playlist.merged_playlist_id").eq(merged_id))
                .filter(
                    playlist
                        .alias
                        .as_ref()
                        .and_then(|alias| alias.merged_groups_condition()),
                )
        }
        // An alias without a target has no groups query: the editor's 500
        _ => return Ok(exceptions::server_error(&request)),
    };
    let live_channels = db::table("channels").filter(
        col("groups.id").eq(col("channels.group_id"))
            & col("enabled").eq(true)
            & col("is_vod").eq(false)
            & col("channels.is_aio_failover_clone").eq(false),
    );
    let groups: Vec<(i64, Option<String>)> = owned
        .filter(db::exists(live_channels) & col("groups.deleted_at").is_null())
        .order_by(col("sort_order").asc())
        .get()
        .await?;

    // `with('enabled_live_channels:id,group_id')`: one query for every group's channels
    let mut members: Vec<(i64, i64)> = Vec::new();
    if !groups.is_empty() {
        let ids: Vec<i64> = groups.iter().map(|(id, _)| *id).collect();
        members = db::table("channels")
            .select(["group_id", "id"])
            .filter(
                col("channels.group_id").is_in(ids)
                    & col("is_vod").eq(false)
                    & col("enabled").eq(true)
                    & col("channels.is_aio_failover_clone").eq(false),
            )
            .get()
            .await?;
    }
    let profiles: Vec<Value> = groups
        .into_iter()
        .map(|(id, name)| {
            let channels: Vec<i64> = members
                .iter()
                .filter(|(group_id, _)| *group_id == id)
                .map(|(_, channel_id)| *channel_id)
                .collect();
            json!({ "id": id, "name": name, "channels": channels })
        })
        .collect();
    Ok(php_json(200, &Value::Array(profiles)))
}

/// A custom playlist's profiles: its tags carried by its enabled live channels, in tag
/// order, each with those channels (through `taggables`).
async fn custom_profiles(playlist: &Playlist, custom_playlist_id: i64, tag_type: &str) -> laravel::Result<Response> {
    let channel_ids: Vec<i64> = channels::related(playlist)
        .await?
        .filter(col("channels.enabled").eq(true) & col("channels.is_vod").eq(false))
        .pluck::<i64>("channels.id")
        .await?;

    let carried = db::table("taggables")
        .select(["tag_id"])
        .filter(col("taggable_type").eq(channels::CHANNEL_MORPH) & col("taggable_id").is_in(channel_ids.clone()));
    let tags: Vec<(i64, Option<Value>)> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .select(["tags.id", "tags.name"])
        .filter(
            col("taggables.taggable_id").eq(custom_playlist_id)
                & col("taggables.taggable_type").eq("custom_playlist")
                & col("type").eq(tag_type)
                & col("id").is_in(carried),
        )
        .order_by(col("order_column").asc())
        .get()
        .await?;

    let mut profiles: Vec<Value> = Vec::new();
    for (tag_id, name) in tags {
        let tagged = db::table("taggables")
            .filter(
                col("taggable_type").eq(channels::CHANNEL_MORPH)
                    & col("tag_id").eq(tag_id)
                    & col("taggable_id").is_in(channel_ids.clone()),
            )
            .pluck::<i64>("taggable_id")
            .await?;
        let name = name.unwrap_or(Value::Null);
        profiles.push(json!({ "id": tag_id, "name": alias::tag_name(&name), "channels": tagged }));
    }
    Ok(php_json(200, &Value::Array(profiles)))
}

/// `channels()`: the playlist's enabled live channels by number, a page at a time, with
/// their streams and probe stats on request, and the total in `X-Total-Count`.
async fn channel_list(request: Request) -> laravel::Result<Response> {
    let playlist = playlist_or_respond!(request);
    let input = super::xtream::input(&request);
    let limit = input.get("limit").map_or(2000, php::int).min(10_000);
    let offset = input.get("offset").map_or(0, php::int).max(0);
    let include_streams = input.boolean("include_streams");

    let live = channels::related(&playlist)
        .await?
        .filter(col("channels.enabled").eq(true) & col("channels.is_vod").eq(false));
    let total = i64::try_from(live.count().await?).unwrap_or(i64::MAX);
    let rows = live
        .select([
            "channels.id",
            "channels.uuid",
            "channels.name",
            "channels.name_custom",
            "channels.channel",
            "channels.channel_minor",
            "channels.source_id",
            "channels.stream_id",
            "channels.stream_stats",
        ])
        .order_by(col("channels.channel").asc())
        // The editor's `orderByRaw()`
        .order_by(db::raw!("COALESCE(channels.channel_minor, 0)"))
        // Ties (unnumbered channels) need a stable order for paging
        .order_by(col("channels.id").asc())
        // Laravel drops a negative limit
        .when_some(u64::try_from(limit).ok(), |query, limit| query.limit(limit))
        .offset(u64::try_from(offset).unwrap_or(0))
        .get::<ListedChannel>()
        .await?;

    let mut result: Vec<Value> = Vec::new();
    for row in rows {
        let id = row.id;
        let name = row.name_custom.or(row.name);
        let number = row.channel.filter(|number| *number != 0);
        let minor = row.channel_minor.filter(|minor| *minor != 0);
        let source_id = row.source_id;
        let stream_id = row.stream_id;
        // Dispatcharr stores channel numbers as floats, so a sub-channel reports as 5.1
        let channel_number = match (number, minor) {
            (None, _) => Value::Null,
            (Some(number), None) => Value::from(number),
            (Some(number), Some(minor)) => {
                let formatted = match numbering::format(Some(i64::from(number)), Some(i64::from(minor))) {
                    Some(numbering::Number::Sub(text)) => text,
                    Some(numbering::Number::Whole(whole)) => whole.to_string(),
                    None => String::new(),
                };
                Value::from(formatted.parse::<f64>().unwrap_or(0.0))
            }
        };
        let mut entry = json!({
            "id": id,
            "uuid": row.uuid,
            "name": name,
            "channel_number": channel_number,
            "tvg_id": source_id.clone().or(stream_id).unwrap_or_else(|| id.to_string()),
            "tvc_guide_stationid": "",
        });
        if include_streams {
            let stats = crate::xtream::streams::emby_stream_stats(row.stream_stats.as_ref());
            entry["streams"] = json!([{
                "id": id,
                "name": name,
                "stream_id": provider_stream_id(source_id.as_deref(), id),
                "stream_stats": stats.filter(php::truthy),
            }]);
        }
        result.push(entry);
    }
    let mut response = php_json(200, &Value::Array(result));
    if let Ok(value) = HeaderValue::from_str(&total.to_string()) {
        response.headers_mut().insert("x-total-count", value);
    }
    Ok(response)
}

/// A channel as `channels()` lists it.
#[derive(db::FromRow)]
struct ListedChannel {
    id: i64,
    uuid: Option<String>,
    name: Option<String>,
    name_custom: Option<String>,
    channel: Option<i32>,
    channel_minor: Option<i16>,
    source_id: Option<String>,
    stream_id: Option<String>,
    stream_stats: Option<Value>,
}

/// `is_numeric($channel->source_id) ? (int) $channel->source_id : $channel->id`.
fn provider_stream_id(source_id: Option<&str>, id: i64) -> i64 {
    match source_id.map(|source| Value::String(source.to_owned())) {
        Some(source) if php::is_numeric(&source) => php::int(&source),
        _ => id,
    }
}

/// `whereNumber('streamId')`, then the controller's `int` parameter.
fn stream_id(segment: &str) -> Option<i64> {
    (!segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| segment.parse().ok())
        .flatten()
}

/// `resolveVodChannelByStreamId()`: the enabled movie with this internal id, else the one
/// with this provider id.
async fn vod_channel(
    playlist: &Playlist,
    stream_id: i64,
) -> laravel::Result<Option<(i64, Option<String>, Option<String>, Option<String>)>> {
    for by_id in [true, false] {
        let matches = if by_id {
            col("channels.id").eq(stream_id)
        } else {
            col("channels.source_id").eq(stream_id.to_string())
        };
        let found = channels::related(playlist)
            .await?
            .select([
                "channels.id",
                "channels.uuid",
                "channels.name",
                "channels.name_custom",
                "channels.source_id",
            ])
            .filter(col("channels.is_vod").eq(true) & col("channels.enabled").eq(true) & matches)
            .first::<(i64, Option<String>, Option<String>, Option<String>, Option<String>)>()
            .await?;
        if let Some((id, uuid, name, name_custom, source_id)) = found {
            return Ok(Some((id, uuid, name_custom.or(name), source_id)));
        }
    }
    Ok(None)
}

/// `vodMovieDetail()`: a movie's id and UUID.
async fn movie_detail(request: Request, segment: String) -> laravel::Result<Response> {
    let Some(stream_id) = stream_id(&segment) else {
        return Ok(exceptions::route_not_found(&request));
    };
    let playlist = playlist_or_respond!(request);
    match vod_channel(&playlist, stream_id).await? {
        Some((id, uuid, _, _)) => Ok(php_json(200, &json!({ "id": id, "uuid": uuid }))),
        None => Ok(detail(404, "Movie not found")),
    }
}

/// `vodMovieProviders()`: the movie's one provider stream (none when not found).
async fn movie_providers(request: Request, segment: String) -> laravel::Result<Response> {
    let Some(stream_id) = stream_id(&segment) else {
        return Ok(exceptions::route_not_found(&request));
    };
    let playlist = playlist_or_respond!(request);
    match vod_channel(&playlist, stream_id).await? {
        Some((id, _, name, source_id)) => Ok(php_json(
            200,
            &json!([{ "id": id, "stream_id": provider_stream_id(source_id.as_deref(), id), "name": name }]),
        )),
        None => Ok(php_json(200, &json!([]))),
    }
}

/// The app key as lcobucci's `InMemory` holds it (`base64:` keys decoded).
fn signing_key() -> Vec<u8> {
    let key = laravel::config().app.key.clone().unwrap_or_default();
    match key.strip_prefix("base64:") {
        Some(encoded) => hash::base64_decode(encoded),
        None => key.into_bytes(),
    }
}

/// HS256 refuses keys shorter than 256 bits (`InvalidKeyProvided::tooShort()`).
fn hmac() -> Option<Hmac<Sha256>> {
    let key = signing_key();
    (key.len() >= 32).then(|| <Hmac<Sha256> as KeyInit>::new_from_slice(&key).expect("HMAC takes any key length"))
}

/// `createToken()`: `iat` and `exp` from the real clock (`new DateTimeImmutable`, to the
/// microsecond), then the payload's own claims, signed HS256.
fn create_token(payload: &Map<String, Value>, ttl: i64) -> Option<String> {
    let mut mac = hmac()?;
    let now = laravel::time::Timestamp::now();
    let micros = now.subsec_microsecond();
    let date = |second: i64| -> Value {
        // `MicrosecondBasedDateConversion`: whole seconds as an integer, else `U.u` as a float
        if micros == 0 {
            Value::from(second)
        } else {
            format!("{second}.{micros:06}")
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map_or(Value::from(second), Value::Number)
        }
    };
    let mut claims = Map::new();
    claims.insert("iat".into(), date(now.as_second()));
    claims.insert("exp".into(), date(now.as_second() + ttl));
    for (key, value) in payload {
        if !REGISTERED_CLAIMS.contains(&key.as_str()) {
            claims.insert(key.clone(), value.clone());
        }
    }
    let header = base64url_encode(br#"{"typ":"JWT","alg":"HS256"}"#);
    let body = base64url_encode(serde_json::to_string(&Value::Object(claims)).ok()?.as_bytes());
    let signing_input = format!("{header}.{body}");
    mac.update(signing_input.as_bytes());
    let signature = base64url_encode(&mac.finalize().into_bytes());
    Some(format!("{signing_input}.{signature}"))
}

/// `verifyToken()`: the claims (dates as Unix seconds) of a well-formed token signed HS256
/// with the app key, expired or not.
pub(super) fn verify_token(token: &str) -> Option<Map<String, Value>> {
    let parts: Vec<&str> = token.split('.').collect();
    let [header, body, signature] = parts.as_slice() else {
        return None;
    };
    let header: Value = serde_json::from_slice(&base64url_decode(header)?).ok()?;
    let header = match header {
        Value::Object(header) => header,
        _ => return None,
    };
    if header.contains_key("enc") {
        return None;
    }
    let Value::Object(mut claims) = serde_json::from_slice::<Value>(&base64url_decode(body)?).ok()? else {
        return None;
    };
    let signature = base64url_decode(signature)?;
    for claim in ["iat", "nbf", "exp"] {
        if let Some(value) = claims.get(claim) {
            let seconds = date_claim(value)?;
            claims.insert(claim.into(), Value::from(seconds));
        }
    }
    // `SignedWith`: the header names this signer, and the signature matches
    if header.get("alg").and_then(Value::as_str) != Some("HS256") {
        return None;
    }
    let mut mac = hmac()?;
    mac.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
    mac.verify_slice(&signature).ok()?;
    Some(claims)
}

/// The parser's `convertDate()` then `getTimestamp()`: a numeric claim, to the microsecond,
/// floored to its second.
fn date_claim(value: &Value) -> Option<i64> {
    let seconds = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(_) if php::is_numeric(value) => value.as_str()?.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    let rounded = (seconds * 1_000_000.0).round() / 1_000_000.0;
    rounded.is_finite().then(|| rounded.floor() as i64)
}

const URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding (`SODIUM_BASE64_VARIANT_URLSAFE_NO_PADDING`).
fn base64url_encode(bytes: &[u8]) -> String {
    hash::base64_encode(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

/// Strict base64url without padding: anything outside the alphabet, padding or stray bits
/// make the token unparseable.
fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for character in text.bytes() {
        let value = URL_ALPHABET.iter().position(|candidate| *candidate == character)? as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    (buffer == 0).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_round_trips_and_rejects_padding() {
        for input in [&b""[..], b"f", b"fo", b"foo", b"\xff\xfe\xfd\xfc"] {
            let encoded = base64url_encode(input);
            assert_eq!(base64url_decode(&encoded).as_deref(), Some(input));
        }
        assert_eq!(base64url_decode("Zg=="), None);
        assert_eq!(base64url_decode("Zh"), None);
    }

    #[test]
    fn date_claims_floor_to_the_second() {
        assert_eq!(date_claim(&json!(1_764_599_025.999_999)), Some(1_764_599_025));
        assert_eq!(date_claim(&json!("1764599025")), Some(1_764_599_025));
        assert_eq!(date_claim(&json!(true)), None);
    }
}
