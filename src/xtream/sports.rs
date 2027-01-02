//! The Sports actions (`get_sports_fixtures`, `get_sports_channels`,
//! `get_sports_fixture_details`, `get_sports_teams`, the follows), and the panel's `sports`
//! capability. Every action is gated on the setting that advertises the feature.

use std::collections::{HashMap, HashSet};

use laravel::db::col;
use laravel::model::{create, update};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::validation::{Rule, failing_fields};
use super::viewers::{context_viewer, now as wall_now};
use super::{Context, Reply, streams};
use crate::models::{PlaylistViewer, ViewerSportsFollow};
use crate::playlist::output::channels::{self as playlist_channels, OutputChannel, Vod};
use crate::playlist::output::m3u::{self, Environment};
use crate::sports::{MAX_RANGE_DAYS, Sports, channels, thesportsdb};
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::url::rawurlencode;

/// The Sports actions.
pub const ACTIONS: [&str; 7] = [
    "get_sports_fixtures",
    "get_sports_channels",
    "get_sports_fixture_details",
    "get_sports_teams",
    "get_sports_follows",
    "toggle_sports_follow",
    "sync_sports_follows",
];

/// `get_sports_channels` matches against the guide, so it serves about a day at a time.
const CHANNELS_MAX_RANGE_SECONDS: i64 = 2 * 86_400;
const LEAGUES_MAX_LENGTH: f64 = 32_000.0;
/// `SPORTS_TEAM_KEY_PATTERN`.
const TEAM_KEY_PATTERN: &str = "/^([a-z0-9-]+\\/[a-z0-9._-]+):([A-Za-z0-9-]+)$/";

/// `SportsService::isEnabled()`: ESPN is on, or TheSportsDB is on with a usable key.
pub fn is_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("sports_espn_enabled", false)
        || (settings.bool("sports_tsdb_enabled", false)
            && thesportsdb::is_usable_key(&settings.string("sports_tsdb_api_key").unwrap_or_default()))
}

fn sports(context: &Context) -> Sports {
    Sports::new(&context.settings, context.now, context.timezone.clone())
}

fn environment(context: &Context) -> Environment {
    Environment::new(context.root_url.clone(), context.settings.clone())
}

/// `sport_names` as PHP's `array_column()` leaves them: an empty list when there are none.
fn sport_names(sports: &Sports) -> Value {
    let names = sports.sport_names();
    if names.is_empty() {
        json!([])
    } else {
        Value::Object(names)
    }
}

/// The panel's `sports` capability.
pub async fn capability(settings: &GeneralSettings) -> laravel::Result<Value> {
    let sports = Sports::new(settings, crate::support::app_time::instant(), TimeZone::UTC);
    Ok(json!({
        "api_version": 1,
        "actions": {
            "fixtures": "get_sports_fixtures",
            "channels": "get_sports_channels",
            "details": "get_sports_fixture_details",
            "teams": "get_sports_teams",
            "follows": "get_sports_follows",
            "toggle_follow": "toggle_sports_follow",
            "sync_follows": "sync_sports_follows",
        },
        "max_range_days": MAX_RANGE_DAYS,
        "leagues": sports.client_leagues(),
        "sport_names": sport_names(&sports),
        "enriched_channels": true,
    }))
}

/// Answers a Sports action.
pub async fn handle(context: &Context, action: &str) -> laravel::Result<Reply> {
    if !is_enabled(&context.settings) {
        return Ok(Reply::error(403, "Sports is not enabled"));
    }
    match action {
        "get_sports_fixtures" => fixtures(context).await,
        "get_sports_channels" => channels_action(context).await,
        "get_sports_fixture_details" => fixture_details(context).await,
        "get_sports_teams" => teams(context).await,
        "get_sports_follows" => follows(context).await,
        "toggle_sports_follow" => toggle_follow(context).await,
        _ => sync_follows(context).await,
    }
}

fn invalid(fields: &[String]) -> Reply {
    Reply::status(422, json!({ "error": "Invalid parameters", "fields": fields }))
}

/// The league ids a request names: comma-separated, trimmed, blanks dropped.
fn league_ids(context: &Context) -> Vec<String> {
    context
        .input
        .string("leagues")
        .unwrap_or_default()
        .split(',')
        .map(crate::support::strings::trim)
        .filter(|id| !crate::support::strings::falsy(id))
        .map(str::to_owned)
        .collect()
}

/// `Carbon::createFromTimestampUTC((int) $request->input($key))`.
fn instant(context: &Context, key: &str) -> Timestamp {
    Timestamp::from_second(context.input.get(key).map_or(0, php::int)).unwrap_or(context.now)
}

/// `get_sports_fixtures`.
async fn fixtures(context: &Context) -> laravel::Result<Reply> {
    let failing = failing_fields(
        &context.input,
        &[
            (
                "leagues",
                &[Rule::Required, Rule::String, Rule::Max(LEAGUES_MAX_LENGTH)],
            ),
            ("from", &[Rule::Required, Rule::Integer, Rule::Min(0.0)]),
            ("to", &[Rule::Required, Rule::Integer, Rule::Gt("from")]),
        ],
    );
    if !failing.is_empty() {
        return Ok(invalid(&failing));
    }
    let fixtures = sports(context)
        .fixtures(
            &league_ids(context),
            instant(context, "from"),
            instant(context, "to"),
            &environment(context),
        )
        .await;
    Ok(Reply::ok(json!({ "fixtures": fixtures })))
}

/// `get_sports_channels`: the playlist's channels showing each game, a day or so at a time.
async fn channels_action(context: &Context) -> laravel::Result<Reply> {
    let max = (context.input.get("from").map_or(0, php::int) + CHANNELS_MAX_RANGE_SECONDS) as f64;
    let to_rules = [Rule::Required, Rule::Integer, Rule::Gt("from"), Rule::Max(max)];
    let failing = failing_fields(
        &context.input,
        &[
            (
                "leagues",
                &[Rule::Required, Rule::String, Rule::Max(LEAGUES_MAX_LENGTH)],
            ),
            ("from", &[Rule::Required, Rule::Integer, Rule::Min(0.0)]),
            ("to", &to_rules),
        ],
    );
    if !failing.is_empty() {
        return Ok(invalid(&failing));
    }
    let found = channels::channels_for(
        &sports(context),
        &context.login.playlist,
        &league_ids(context),
        instant(context, "from"),
        instant(context, "to"),
    )
    .await?;
    let enriched = enrich_channels(context, found).await?;
    Ok(Reply::ok(json!({ "channels": enriched })))
}

/// Adds safe playback metadata for channels matched by `get_sports_channels`, scoped to the
/// caller's own playlist so sports-only channels resolve even though live listings omit them.
async fn enrich_channels(context: &Context, found: Value) -> laravel::Result<Value> {
    let Value::Object(games) = found else {
        return Ok(found);
    };
    let ids: HashSet<i64> = games
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|entry| entry.get("stream_id").and_then(Value::as_i64))
        .collect();
    if ids.is_empty() {
        return Ok(Value::Object(games));
    }

    let records: HashMap<i64, OutputChannel> =
        playlist_channels::scope_including_sports_only(&context.login.playlist, Vod::None)
            .await?
            .select(["channels.*", "epg_channels.icon as epg_icon"])
            .filter(col("channels.id").is_in(ids))
            .get::<OutputChannel>()
            .await?
            .into_iter()
            .map(|channel| (channel.id, channel))
            .collect();

    let environment = environment(context);
    let base_url = context.base_url.trim_end_matches('/');
    let username = rawurlencode(&context.login.username);
    let password = rawurlencode(&context.login.password);
    let proxy_format = m3u::proxy_output_format(None, &context.login.playlist);
    let proxy_logos = context.login.playlist.enable_logo_proxy;
    let proxy_enabled = context.login.playlist.enable_proxy;

    let mut out = Map::with_capacity(games.len());
    for (game_key, matches) in games {
        let mut enriched = Vec::new();
        for entry in matches.as_array().into_iter().flatten() {
            let Some(stream_id) = entry.get("stream_id").and_then(Value::as_i64) else {
                continue;
            };
            let Some(channel) = records.get(&stream_id) else {
                continue;
            };
            let container_extension = if proxy_enabled {
                proxy_format.clone()
            } else {
                channel
                    .container_extension
                    .clone()
                    .filter(|ext| !ext.trim().is_empty())
                    .unwrap_or_else(|| proxy_format.clone())
            };
            let icon = streams::stream_icon(channel, &environment, &context.base_url, proxy_logos, None);
            let url = format!("{base_url}/live/{username}/{password}/{stream_id}.{container_extension}");
            let program_title = entry.get("program_title").cloned().unwrap_or(Value::Null);
            enriched.push(json!({
                "stream_id": stream_id,
                "program_title": program_title,
                "name": channel.title_custom.clone().or_else(|| channel.title.clone()),
                "stream_icon": icon,
                "container_extension": container_extension,
                "url": url,
            }));
        }
        out.insert(game_key, Value::Array(enriched));
    }
    Ok(Value::Object(out))
}

/// `get_sports_fixture_details`.
async fn fixture_details(context: &Context) -> laravel::Result<Reply> {
    let failing = failing_fields(
        &context.input,
        &[
            ("league", &[Rule::Required, Rule::String, Rule::Max(100.0)]),
            (
                "fixture",
                &[
                    Rule::Required,
                    Rule::String,
                    Rule::Max(64.0),
                    Rule::Regex("/^[A-Za-z0-9._-]+$/"),
                ],
            ),
        ],
    );
    if !failing.is_empty() {
        return Ok(invalid(&failing));
    }
    let details = sports(context)
        .fixture_details(
            &context.input.string("league").unwrap_or_default(),
            &context.input.string("fixture").unwrap_or_default(),
            &environment(context),
        )
        .await;
    Ok(Reply::ok(json!({ "details": details })))
}

/// `get_sports_teams`.
async fn teams(context: &Context) -> laravel::Result<Reply> {
    let sports = sports(context);
    let league_id = context.input.string("league").unwrap_or_default();
    if sports.find_league(&league_id).is_none() {
        return Ok(invalid(&["league".to_owned()]));
    }
    let teams = sports.teams(&league_id, &environment(context)).await;
    Ok(Reply::ok(json!({ "teams": teams })))
}

/// The viewer the request acts for, or the reply when there's none.
async fn viewer(context: &Context) -> laravel::Result<Result<PlaylistViewer, Reply>> {
    Ok(match context_viewer(context).await? {
        Err(reply) => Err(reply),
        Ok(None) => Err(Reply::error(404, "Viewer not found")),
        Ok(Some(viewer)) => Ok(viewer),
    })
}

/// `get_sports_follows`.
async fn follows(context: &Context) -> laravel::Result<Reply> {
    let viewer = match viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    Ok(Reply::ok(
        json!({ "follows": present_follows(context, &viewer).await? }),
    ))
}

/// `parseSportsTeamKey()`: the league and team of a follow key, when the league is offered.
fn parse_team_key(sports: &Sports, team_key: &str) -> Option<(String, String)> {
    let pattern = crate::support::pcre::Pattern::compile(TEAM_KEY_PATTERN).ok()?;
    let groups = pattern.groups(team_key)?;
    let (league_id, team_id) = (groups.get(1)?.clone(), groups.get(2)?.clone());
    sports.find_league(&league_id)?;
    Some((league_id, team_id))
}

/// `toggle_sports_follow`: follow or unfollow one team; answers with the whole list.
async fn toggle_follow(context: &Context) -> laravel::Result<Reply> {
    // `$request->boolean('followed', true)`
    let followed = match context.input.get("followed") {
        None => true,
        Some(_) => context.input.boolean("followed"),
    };
    let name_rules: [Rule; 3] = [
        if followed { Rule::Required } else { Rule::Nullable },
        Rule::String,
        Rule::Max(255.0),
    ];
    let failing = failing_fields(
        &context.input,
        &[
            (
                "team_key",
                &[
                    Rule::Required,
                    Rule::String,
                    Rule::Max(120.0),
                    Rule::Regex(TEAM_KEY_PATTERN),
                ],
            ),
            ("name", &name_rules),
        ],
    );
    let sports = sports(context);
    let team_key = context.input.string("team_key").unwrap_or_default();
    let key = parse_team_key(&sports, &team_key);
    if !failing.is_empty() || key.is_none() {
        let fields = if failing.is_empty() {
            vec!["team_key".to_owned()]
        } else {
            failing
        };
        return Ok(invalid(&fields));
    }
    let viewer = match viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    if followed {
        let (league_id, team_id) = key.unwrap_or_default();
        let name = context.input.string("name").unwrap_or_default();
        store_follow(context, &viewer, &team_key, &league_id, &team_id, &name).await?;
    } else {
        let raw_key = context.input.get("team_key").map(php::to_string).unwrap_or_default();
        ViewerSportsFollow::query()
            .filter(ViewerSportsFollow::playlist_viewer_id.eq(viewer.id) & ViewerSportsFollow::team_key.eq(raw_key))
            .delete()
            .await?;
    }
    Ok(Reply::ok(
        json!({ "follows": present_follows(context, &viewer).await? }),
    ))
}

/// `sync_sports_follows`: the posted follows unioned into the viewer's; never removes one.
async fn sync_follows(context: &Context) -> laravel::Result<Reply> {
    let items: Vec<Value> = match context.input.get("follows") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        Some(_) => return Ok(invalid(&["follows".to_owned()])),
    };
    let viewer = match viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    let sports = sports(context);
    for item in items.iter().take(500) {
        let (Some(team_key), Some(name)) = (
            item.get("team_key")
                .and_then(Value::as_str)
                .filter(|_| item.is_object()),
            item.get("name").and_then(Value::as_str).filter(|_| item.is_object()),
        ) else {
            continue;
        };
        if name.is_empty() || name.chars().count() > 255 {
            continue;
        }
        if let Some((league_id, team_id)) = parse_team_key(&sports, team_key) {
            store_follow(context, &viewer, team_key, &league_id, &team_id, name).await?;
        }
    }
    Ok(Reply::ok(
        json!({ "follows": present_follows(context, &viewer).await? }),
    ))
}

/// `storeSportsFollow()`: `updateOrCreate()` on the viewer's follow of this key.
async fn store_follow(
    context: &Context,
    viewer: &PlaylistViewer,
    team_key: &str,
    league_id: &str,
    team_id: &str,
    name: &str,
) -> laravel::Result<()> {
    let now = wall_now(context);
    let existing = ViewerSportsFollow::query()
        .filter(ViewerSportsFollow::playlist_viewer_id.eq(viewer.id) & ViewerSportsFollow::team_key.eq(team_key))
        .first()
        .await?;
    match existing {
        Some(follow) => {
            if follow.league_id != league_id || follow.team_id != team_id || follow.name != name {
                update!(ViewerSportsFollow::query().filter(ViewerSportsFollow::id.eq(follow.id)) {
                    league_id: league_id.to_owned(),
                    team_id: team_id.to_owned(),
                    name: name.to_owned(),
                    updated_at: Some(now),
                })
                .await?;
            }
        }
        None => {
            create!(ViewerSportsFollow {
                playlist_viewer_id: viewer.id,
                team_key: team_key.to_owned(),
                league_id: league_id.to_owned(),
                team_id: team_id.to_owned(),
                name: name.to_owned(),
                followed_at: now,
                created_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
        }
    }
    Ok(())
}

/// `presentSportsFollows()`: oldest first, crests from the cached team lists (proxied).
async fn present_follows(context: &Context, viewer: &PlaylistViewer) -> laravel::Result<Vec<Value>> {
    let follows = ViewerSportsFollow::query()
        .filter(ViewerSportsFollow::playlist_viewer_id.eq(viewer.id))
        .order_by(ViewerSportsFollow::followed_at)
        .order_by(ViewerSportsFollow::id)
        .get()
        .await?;
    let sports = sports(context);
    let environment = environment(context);
    let mut logos: Vec<(String, Vec<Value>)> = Vec::new();
    for follow in &follows {
        if !logos.iter().any(|(league_id, _)| *league_id == follow.league_id) {
            let teams = sports.teams(&follow.league_id, &environment).await;
            logos.push((follow.league_id.clone(), teams));
        }
    }
    Ok(follows
        .iter()
        .map(|follow| {
            let logo = logos
                .iter()
                .find(|(league_id, _)| *league_id == follow.league_id)
                .and_then(|(_, teams)| {
                    teams
                        .iter()
                        .rev()
                        .find(|team| php::to_string(&team["id"]) == follow.team_id)
                        .map(|team| team["logo"].clone())
                })
                .unwrap_or(Value::Null);
            json!({
                "team_key": follow.team_key,
                "league_id": follow.league_id,
                "team_id": follow.team_id,
                "name": follow.name,
                "logo": logo,
                "followed_at": crate::sports::value::zulu(crate::support::app_time::from_wall_clock(follow.followed_at, &context.timezone)),
            })
        })
        .collect())
}
