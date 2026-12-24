//! A scrubber's create and edit form (`ChannelScrubberResource::getForm()`): its playlist, the
//! check method, performance and scan scope. A new scrubber runs at once (the model's
//! `created` hook).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::InvalidInput;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{access, find};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Choice, Field, Form, FormSection, FormTab, Method, toast};
use crate::models::{ChannelScrubber, User};
use crate::support::{app_time, strings};
use laravel::lang;

/// A scrubber's form page.
#[derive(Page)]
#[page("channel-scrubbers/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

#[derive(db::FromRow)]
struct PlaylistOption {
    id: i64,
    name: String,
    auto_merge_channels_enabled: bool,
}

async fn playlists(user: &User) -> laravel::Result<Vec<PlaylistOption>> {
    db::table("playlists")
        .select(["id", "name", "auto_merge_channels_enabled"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("id").asc())
        .get()
        .await
}

async fn form(user: &User, scrubber: Option<&ChannelScrubber>) -> laravel::Result<Form> {
    let playlists = playlists(user).await?;
    // "Rebuild failovers after scan" hides for a playlist without auto-merge
    let without_merge: Vec<String> = playlists
        .iter()
        .filter(|playlist| !playlist.auto_merge_channels_enabled)
        .map(|playlist| playlist.id.to_string())
        .collect();
    let options: Vec<(String, String)> = playlists
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect();
    let sections = vec![
        FormSection::new(
            None,
            vec![
                Field::text("name", "Name").column_span_full(),
                Field::select("playlist_id", "Playlist", options)
                    .help("Select the playlist whose channels you want to scrub."),
                Field::toggle("recurring", "Recurring")
                    .help("Automatically run this scrubber after each source sync."),
            ],
        )
        .columns(2),
        FormSection::new(
            Some("Check Method"),
            vec![
                Field::buttons(
                    "check_method",
                    "Check Method",
                    vec![
                        Choice::new("http", "HTTP").description("Sends a quick HEAD request to each stream URL. Very fast, but may produce false positives for streams that require active connections (e.g. some providers reject HEAD requests). Recommended for large playlists."),
                        Choice::new("ffprobe", "FFprobe").description("Uses ffprobe to attempt to open each stream and verify it returns valid media data. Much more reliable and accurate, but significantly slower - expect long run times for large playlists."),
                    ],
                )
                .column_span_full(),
                Field::toggle("save_stream_stats", "Save stream stats")
                    .help("Save the resolution, codecs and bitrate each check reads, for live channels with probing on. Uses the same FFprobe check, so it adds no connections.")
                    .visible_when_equals("check_method", "ffprobe")
                    .column_span_full(),
            ],
        ),
        FormSection::new(
            Some("Performance"),
            vec![
                Field::toggle("use_batching", "Parallel processing")
                    .info("Dispatches jobs simultaneously instead of sequentially. Leave off if you encounter issues or run into provider limitations.")
                    .help("Process in parallel rather than one-at-a-time for significantly faster results."),
                Field::number("probe_timeout", "Probe timeout (seconds)", Some(3), Some(30))
                    .info("How long to wait for each stream to respond before marking it dead. Lower values are faster but may produce false positives on slow providers.")
                    .help("Seconds to wait per stream (3-30). Streams that do not respond within this window are marked dead."),
            ],
        )
        .columns(2),
        FormSection::new(
            Some("Scan Scope"),
            vec![
                Field::buttons(
                    "scan_scope",
                    "Channels to check",
                    vec![
                        Choice::new(SCOPE_ENABLED, "Enabled channels").description("Checks only the channels that are enabled."),
                        Choice::new(SCOPE_FAILOVERS, "Enabled channels and failovers").description("Also checks both sides of every failover, including disabled backups, and keeps retrying channels found dead until they're live again or the retries are reset. Other disabled channels are skipped."),
                        Choice::new(SCOPE_ALL, "All channels").description("Also checks every disabled channel. Warning: this can result in a very large number of connections to the provider and significantly longer run times."),
                    ],
                )
                .column_span_full(),
                Field::toggle("include_vod", "Include VOD")
                    .help("Also check VOD channel links in addition to live channels."),
                Field::toggle("disable_dead", "Disable dead channels")
                    .info("Channels that fail the probe will be disabled. Turn off to run the scrubber in read-only mode - dead links are logged but no channels are changed.")
                    .help("Automatically disable channels whose stream URL is unreachable."),
                Field::toggle("enable_live", "Re-enable live channels")
                    .info("Channels that were previously disabled but are now responding will be re-enabled. Keep this off when auto-merge decides which channel of a failover is visible.")
                    .help("Re-enable disabled channels that are found to be live.")
                    .visible_when_equals("scan_scope", json!([SCOPE_FAILOVERS, SCOPE_ALL])),
                Field::toggle("protect_failover_channels", "Keep failover channels hidden")
                    .info("When re-enabling live channels, channels that are disabled because they are configured as failovers will be logged as live but left disabled.")
                    .help("Prevents the scrubber from undoing auto-merge failover deactivation while still counting live failover channels as live.")
                    .visible_when_equals("scan_scope", json!([SCOPE_FAILOVERS, SCOPE_ALL]))
                    .visible_when("enable_live"),
                Field::toggle("rebuild_failovers_after_scan", "Rebuild failovers after scan")
                    .info("After a successful scrubber scan, dispatch the playlist native auto-merge job so failovers can be rebuilt using fresh scan results.")
                    .help("Runs native auto-merge after this scrubber completes when source auto-merge is enabled.")
                    .hidden_when_all(&[("playlist_id", json!(without_merge))])
                    .column_span_full(),
            ],
        )
        .columns(2),
    ];
    let (url, method, submit) = match scrubber {
        Some(scrubber) => (
            format!("/channel-scrubbers/{}", scrubber.id),
            Method::Put,
            "Save changes",
        ),
        None => ("/channel-scrubbers".to_owned(), Method::Post, "Create"),
    };
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("scrubber", "Channel Scrubber", sections)],
        values: values(scrubber),
        submit_label: submit.to_owned(),
    }
    .rules_from::<ScrubberForm>())
}

const SCOPE_ENABLED: &str = "enabled";
const SCOPE_FAILOVERS: &str = "failovers";
const SCOPE_ALL: &str = "all";

/// The "Channels to check" choice a scrubber's `scan_all` and `scan_failovers` make.
fn scan_scope(scrubber: &ChannelScrubber) -> &'static str {
    if scrubber.scan_failovers {
        SCOPE_FAILOVERS
    } else if scrubber.scan_all {
        SCOPE_ALL
    } else {
        SCOPE_ENABLED
    }
}

/// The form's values: a new scrubber's defaults, else the record's.
fn values(scrubber: Option<&ChannelScrubber>) -> BTreeMap<String, Value> {
    let Some(scrubber) = scrubber else {
        return BTreeMap::from([
            ("recurring".to_owned(), json!(false)),
            ("check_method".to_owned(), json!("http")),
            ("save_stream_stats".to_owned(), json!(false)),
            ("use_batching".to_owned(), json!(false)),
            ("probe_timeout".to_owned(), json!(10)),
            ("scan_scope".to_owned(), json!(SCOPE_ENABLED)),
            ("include_vod".to_owned(), json!(false)),
            ("disable_dead".to_owned(), json!(true)),
            ("enable_live".to_owned(), json!(false)),
            ("protect_failover_channels".to_owned(), json!(true)),
            ("rebuild_failovers_after_scan".to_owned(), json!(false)),
        ]);
    };
    BTreeMap::from([
        ("name".to_owned(), json!(scrubber.name)),
        (
            "playlist_id".to_owned(),
            json!(scrubber.playlist_id.map(|id| id.to_string())),
        ),
        ("recurring".to_owned(), json!(scrubber.recurring)),
        ("check_method".to_owned(), json!(scrubber.check_method)),
        ("save_stream_stats".to_owned(), json!(scrubber.save_stream_stats)),
        ("use_batching".to_owned(), json!(scrubber.use_batching)),
        ("probe_timeout".to_owned(), json!(scrubber.probe_timeout)),
        ("scan_scope".to_owned(), json!(scan_scope(scrubber))),
        ("include_vod".to_owned(), json!(scrubber.include_vod)),
        ("disable_dead".to_owned(), json!(scrubber.disable_dead)),
        ("enable_live".to_owned(), json!(scrubber.enable_live)),
        (
            "protect_failover_channels".to_owned(),
            json!(scrubber.protect_failover_channels),
        ),
        (
            "rebuild_failovers_after_scan".to_owned(),
            json!(scrubber.rebuild_failovers_after_scan),
        ),
    ])
}

/// The create page.
pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get!("New channel scrubber"),
        actions: Vec::new(),
        form: form(&user, None).await?,
    }
    .render())
}

/// The edit page.
pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let scrubber = find(&user, id).await?;
    Ok(Edit {
        title: scrubber.name.clone(),
        actions: vec![
            Action::delete(
                "delete",
                "Delete",
                format!("/channel-scrubbers/{}?to=index", scrubber.id),
            )
            .confirm(
                "Delete Channel Scrubber",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&scrubber)).await?,
    }
    .render())
}

/// The form. A toggle the form hides isn't sent, so it keeps its stored (or default) value.
#[laravel::input]
#[validate(anyone)]
pub struct ScrubberForm {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    #[validate(required, label = "Playlist")]
    playlist_id: String,
    recurring: Option<bool>,
    #[validate(required, label = "Check Method")]
    check_method: String,
    save_stream_stats: Option<bool>,
    use_batching: Option<bool>,
    #[validate(required, min_value(3), max_value(30), label = "Probe timeout (seconds)")]
    probe_timeout: i64,
    /// "Channels to check": `enabled`, `failovers` or `all`.
    scan_scope: Option<String>,
    include_vod: Option<bool>,
    disable_dead: Option<bool>,
    enable_live: Option<bool>,
    protect_failover_channels: Option<bool>,
    rebuild_failovers_after_scan: Option<bool>,
}

fn message(rule: &str, attribute: &str) -> String {
    lang::get!(rule, attribute = lang::get!(attribute))
}

/// The columns the form saves, once its playlist is the user's and its method a known one.
async fn saved(user: &User, input: ScrubberForm, stored: Option<&ChannelScrubber>) -> laravel::Result<Values> {
    let mut errors = InvalidInput::new();
    let playlist = input.playlist_id.parse::<i64>().ok();
    let owned = match playlist {
        Some(id) => {
            db::table("playlists")
                .filter(col("id").eq(id) & col("user_id").eq(user.id))
                .exists()
                .await?
        }
        None => false,
    };
    if !owned {
        errors.add(
            "playlist_id",
            message("The selected :attribute is invalid.", "Playlist"),
        );
    }
    if !matches!(input.check_method.as_str(), "http" | "ffprobe") {
        errors.add(
            "check_method",
            message("The selected :attribute is invalid.", "Check Method"),
        );
    }
    let (scan_all, scan_failovers) = match input.scan_scope.as_deref() {
        Some(SCOPE_ENABLED) => (false, false),
        Some(SCOPE_FAILOVERS) => (false, true),
        Some(SCOPE_ALL) => (true, false),
        None => stored.map_or((false, false), |s| (s.scan_all, s.scan_failovers)),
        Some(_) => {
            errors.add(
                "scan_scope",
                message("The selected :attribute is invalid.", "Channels to check"),
            );
            (false, false)
        }
    };
    if !errors.is_empty() {
        return Err(errors.into());
    }
    // The recovery retries start when the scope does: channels found dead before (by this
    // scrubber's other scopes or another scrubber) aren't retried until they're found dead again
    let starts_failovers = scan_failovers && !stored.is_some_and(|s| s.scan_failovers);
    let keep = |sent: Option<bool>, stored_value: fn(&ChannelScrubber) -> bool, default: bool| {
        sent.unwrap_or_else(|| stored.map_or(default, stored_value))
    };
    let mut values = Values::new();
    if starts_failovers {
        values = values.set("recovery_reset_at", fresh_timestamp().await?);
    }
    Ok(values
        .set("name", input.name.trim().to_owned())
        .set("playlist_id", playlist)
        .set("recurring", keep(input.recurring, |s| s.recurring, false))
        .set("check_method", input.check_method)
        .set(
            "save_stream_stats",
            keep(input.save_stream_stats, |s| s.save_stream_stats, false),
        )
        .set("use_batching", keep(input.use_batching, |s| s.use_batching, false))
        .set("probe_timeout", input.probe_timeout)
        .set("scan_all", scan_all)
        .set("scan_failovers", scan_failovers)
        .set("include_vod", keep(input.include_vod, |s| s.include_vod, false))
        .set("disable_dead", keep(input.disable_dead, |s| s.disable_dead, true))
        .set("enable_live", keep(input.enable_live, |s| s.enable_live, false))
        .set(
            "protect_failover_channels",
            keep(input.protect_failover_channels, |s| s.protect_failover_channels, true),
        )
        .set(
            "rebuild_failovers_after_scan",
            keep(
                input.rebuild_failovers_after_scan,
                |s| s.rebuild_failovers_after_scan,
                false,
            ),
        ))
}

/// Create the scrubber and run it (`creating` and `created` hooks: its UUID, then processing
/// and queued).
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ScrubberForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let now = fresh_timestamp().await?;
    let values = saved(&user, input, None)
        .await?
        .set("user_id", user.id)
        .set("uuid", strings::ordered_uuid(app_time::instant()))
        .set("status", "processing")
        .set("progress", 0.0)
        .set("created_at", now)
        .set("updated_at", now);
    let id: i64 = db::table("channel_scrubbers").insert_get_id(values, "id").await?;
    crate::jobs::ProcessChannelScrubber {
        channel_scrubber_id: id,
    }
    .dispatch()
    .await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to("/channel-scrubbers"))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ScrubberForm>,
) -> laravel::Result<Redirect> {
    let scrubber = find(&user, id).await?;
    let values = saved(&user, input, Some(&scrubber))
        .await?
        .set("updated_at", fresh_timestamp().await?);
    ChannelScrubber::query()
        .filter(ChannelScrubber::id.eq(scrubber.id))
        .update_values(values)
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}
