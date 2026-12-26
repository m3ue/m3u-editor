//! A channel's form (`ChannelResource::getForm()`, and the VOD's `VodResource::getForm()`,
//! whose own sections are in `vods::form`): the custom channel's create page (`ListChannels`'
//! "Create Custom Channel" and `createCustomChannel()`) and the edit page (the table's Edit
//! action), with the searches its EPG channel, catchup channel and failover pickers run, and a
//! custom channel's delete.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::model::create;
use laravel::prelude::*;
use laravel::validation::{Rules, Sometimes, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{PATH, channel_number_label, numeric, valid_channel_number};
use crate::http::handlers::ui::resource::list::{AfterDelete, fresh_timestamp, from_slide_over};
use crate::http::handlers::ui::resource::{Action, Choice, Field, Form, FormSection, FormTab, Icon, Method, toast};
use crate::jobs::SyncPlexDvr;
use crate::models::{AedProfile, Channel, ChannelFailover, EpgChannel, Group, OutputCustomPlaylist, Playlist, User};
use crate::playlist::groups::decimal;
use crate::playlist::import::rules::channel_number;
use crate::playlist::output::epg::clear_cache_for_channel_ids;
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::proxy_integration_enabled;
use crate::proxy::stream_profile::StreamProfile;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// `ChannelObserver::saving()`'s refusal.
const MERGED_GROUP: &str =
    "Channels cannot be assigned to a merged group; assign them to one of its child groups instead.";

/// A channel's form page.
#[derive(Page)]
#[page("channels/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// Which list a channel's form belongs to: Live Channels or VOD.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::http::handlers::ui::content) enum Kind {
    Live,
    Vod,
}

impl Kind {
    fn path(self) -> &'static str {
        match self {
            Self::Live => PATH,
            Self::Vod => "/vods",
        }
    }

    fn vod(self) -> bool {
        self == Self::Vod
    }
}

/// The user's channel of that kind.
async fn find(user: &User, kind: Kind, id: i64) -> laravel::Result<Channel> {
    Channel::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::is_vod.eq(kind.vod()))
        .filter(Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

/// A channel's record path, `/channels/create` before it's saved.
fn record_path(kind: Kind, channel: Option<&Channel>) -> String {
    match channel {
        Some(channel) => format!("{}/{}", kind.path(), channel.id),
        None => format!("{}/create", kind.path()),
    }
}

/// A field route's channel: the one being edited, or none for `create`.
async fn find_or_new(user: &User, kind: Kind, record: &str) -> laravel::Result<Option<Channel>> {
    if record == "create" {
        return Ok(None);
    }
    let id = record.parse().ok().or_abort(404)?;
    Ok(Some(find(user, kind, id).await?))
}

fn filled(value: &Option<String>) -> Option<String> {
    value.clone().filter(|value| !value.is_empty())
}

/// PHP's truthiness of a string column (`(bool) '0'` is false).
fn truthy(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|value| !value.is_empty() && value != "0")
}

/// `title_custom ?: title`, then `[playlist]` (`getEffectivePlaylist()`).
pub(in crate::http::handlers::ui) async fn channel_label(channel: &Channel) -> laravel::Result<String> {
    let title = filled(&channel.title_custom)
        .or_else(|| channel.title.clone())
        .unwrap_or_default();
    Ok(format!("{title} [{}]", effective_playlist_name(channel).await?))
}

async fn effective_playlist_name(channel: &Channel) -> laravel::Result<String> {
    if let Some(id) = channel.playlist_id
        && let Some(playlist) = Playlist::query().find(id).await?
    {
        return Ok(playlist.name);
    }
    if let Some(id) = channel.custom_playlist_id
        && let Some(playlist) = OutputCustomPlaylist::query().find(id).await?
    {
        return Ok(playlist.name);
    }
    Ok(lang::get!("Unknown"))
}

/// The create page (`CreateAction` "Create Custom Channel").
/// The create page's query: a custom playlist's "Create Custom Channel" picks it.
#[laravel::query]
pub struct CreateQuery {
    custom_playlist: Option<i64>,
}

pub async fn create(user: Authenticated<User>, Query(query): Query<CreateQuery>) -> laravel::Result<Response> {
    create_page(&user, Kind::Live, query).await
}

pub(in crate::http::handlers::ui::content) async fn create_page(
    user: &User,
    kind: Kind,
    query: CreateQuery,
) -> laravel::Result<Response> {
    let mut form = form(user, kind, None).await?;
    // `getForm(customPlaylist: $ownerRecord)`: the user's custom playlist, picked
    if let Some(id) = query.custom_playlist
        && OutputCustomPlaylist::query()
            .filter(OutputCustomPlaylist::id.eq(id) & OutputCustomPlaylist::user_id.eq(user.id))
            .exists()
            .await?
    {
        form.values
            .insert("custom_playlist_id".to_owned(), json!(id.to_string()));
    }
    Ok(Edit {
        title: lang::get!(match kind {
            Kind::Live => "New Custom Channel",
            Kind::Vod => "New Custom VOD",
        }),
        actions: Vec::new(),
        form,
    }
    .render()
    .into_response())
}

/// The edit page (the table's Edit action), with Delete for a custom channel.
pub async fn edit(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Response> {
    edit_page(&user, Kind::Live, id).await
}

/// The edit page, with Delete for a custom channel (the VOD's row menu deletes any VOD, so its
/// page does too).
pub(in crate::http::handlers::ui::content) async fn edit_page(
    user: &User,
    kind: Kind,
    id: i64,
) -> laravel::Result<Response> {
    let channel = find(user, kind, id).await?;
    let mut actions = Vec::new();
    if kind.vod() {
        actions.push(Action::visit("view", "View VOD", format!("{}/{}", kind.path(), channel.id)).icon(Icon::Eye));
        actions.push(
            Action::delete("delete", "Delete", format!("{}/{}?to=index", kind.path(), channel.id)).confirm(
                "Delete",
                Some("Are you sure you want to delete this VOD channel? This action cannot be undone."),
                "Yes, delete VOD",
            ),
        );
    } else if channel.is_custom.unwrap_or(false) {
        actions.push(
            Action::delete("delete", "Delete", format!("{PATH}/{}?to=index", channel.id)).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        );
    }
    let title = filled(&channel.title_custom)
        .or_else(|| channel.title.clone())
        .unwrap_or_default();
    Ok(Edit {
        title,
        actions,
        form: form(user, kind, Some(&channel)).await?,
    }
    .render()
    .into_response())
}

/// A live channel's switches: enabled and the sort order, then merge, EPG mapping and probing.
fn live_switches(aio: bool) -> Vec<FormSection> {
    let top = FormSection::new(
        None,
        vec![
            Field::toggle("enabled", "Enabled").on(),
            Field::text("sort", "Sort Order").placeholder("Sort Order"),
        ],
    )
    .columns(2);
    let switches = FormSection::new(
        None,
        vec![
            Field::toggle("can_merge", "Can merge").on().disabled(aio).help(if aio {
                "AIOStreams-added channels use their own internal failover mechanism and cannot be merged."
            } else {
                "Allow this channel to be merged during \"Merge Same ID\" jobs."
            }),
            Field::toggle("epg_map_enabled", "Epg map enabled")
                .on()
                .help("Allow mapping EPG to this channel when running EPG mapping jobs."),
            Field::toggle("probe_enabled", "Probe enabled")
                .on()
                .disabled(aio)
                .help(if aio {
                    "AIOStreams-added channels cannot be probed."
                } else {
                    "Allow probing this channel when running source channel probe jobs."
                }),
        ],
    )
    .columns(3);
    vec![top, switches]
}

/// The form, filled with the channel's values (or the create form's defaults).
async fn form(user: &User, kind: Kind, channel: Option<&Channel>) -> laravel::Result<Form> {
    let creating = channel.is_none();
    let vod = kind.vod();
    let path = record_path(kind, channel);
    let is_custom = channel.is_none_or(|channel| channel.is_custom.unwrap_or(false));
    let aio = channel.is_some_and(|channel| channel.aio_integration_id.is_some());
    let default_value = lang::get!("Leave empty to use default value.");
    let provider_default = |field: Field| if is_custom { field } else { field.help(&default_value) };

    let mut sections = if vod {
        vec![
            FormSection::new(
                None,
                vec![
                    Field::toggle("enabled", "Enabled").on().column_span_full(),
                    Field::toggle("can_merge", "Can merge").on().disabled(aio).help(if aio {
                        "AIOStreams-added VODs use their own internal failover mechanism and cannot be merged."
                    } else {
                        "Allow this channel to be merged during \"Merge Same ID\" jobs."
                    }),
                ],
            )
            .columns(2),
        ]
    } else {
        live_switches(aio)
    };
    if creating {
        let playlists = Playlist::query()
            .filter(Playlist::user_id.eq(user.id))
            .get()
            .await?
            .into_iter()
            .map(|playlist| (playlist.id.to_string(), playlist.name));
        let custom_playlists = OutputCustomPlaylist::query()
            .filter(OutputCustomPlaylist::user_id.eq(user.id))
            .get()
            .await?
            .into_iter()
            .map(|playlist| (playlist.id.to_string(), playlist.name));
        let cleared = |other: &'static str| [(other, json!("")), ("group", json!("")), ("group_id", json!(""))];
        sections.push(
            FormSection::new(
                Some("Playlist Type (choose one)"),
                vec![
                    Field::select("playlist_id", "Playlist", playlists)
                        .sets_on_change(None, &cleared("custom_playlist_id")),
                    Field::select("custom_playlist_id", "Custom Playlist", custom_playlists)
                        .sets_on_change(None, &cleared("playlist_id")),
                ],
            )
            .columns(2),
        );
    }

    // General Settings
    let mut general = Vec::new();
    if creating {
        general.push(Field::text("title", "Title"));
    } else {
        general.push(
            Field::text("title_custom", "Title")
                .placeholder(channel.and_then(|channel| channel.title.as_deref()).unwrap_or_default())
                .help("Leave empty to use default value."),
        );
    }
    general.extend([
        provider_default(
            Field::text("name_custom", "Name")
                .note("tvg-name")
                .placeholder(channel.and_then(|channel| channel.name.as_deref()).unwrap_or_default()),
        ),
        provider_default(
            Field::text("stream_id_custom", "ID")
                .note("tvg-id")
                .placeholder(channel.and_then(|channel| channel.stream_id.as_deref()).unwrap_or_default()),
        ),
        Field::text("station_id", "Station ID")
            .note("tvc-guide-stationid")
            .info("Gracenote station ID is a unique identifier for a TV channel in the Gracenote database. It is used to associate the channel with its metadata, such as program listings and other information.")
            .help("Gracenote station ID"),
        if vod {
            Field::text("channel", "Channel No.").note("tvg-chno")
        } else {
            Field::text("channel", "Channel No.")
                .note("tvg-chno")
                .help("Use a decimal for a sub-channel, e.g. 5.1.")
        },
        Field::number("shift", "Time Shift", Some(0), None)
            .note("timeshift")
            .info("Time-shift is features that enable you to access content that has already been broadcast or is currently being broadcast, but at a different time than the original schedule. Time-shift allows you to pause, rewind, or fast-forward live TV, giving you more control over your viewing experience. Your provider must support this feature for it to work.")
            .placeholder("0"),
    ]);
    // The group select follows the playlist, the group title the custom playlist
    let mut group_select = Field::select("group_id", "Group", Vec::new())
        .note("group-title")
        .placeholder("Select a group");
    let mut group_title = Field::text("group", "Group")
        .note("group-title")
        .placeholder("Enter a group title");
    if vod {
        group_select = group_select.column_span_full();
        group_title = group_title.column_span_full();
    }
    match channel {
        None => {
            general.push(
                group_select
                    .options_from(format!("{path}/groups"), &["playlist_id"])
                    .hidden_when_all(&[("playlist_id", json!(""))]),
            );
            general.push(group_title.hidden_when_all(&[("custom_playlist_id", json!(""))]));
        }
        Some(channel) => {
            if let Some(playlist_id) = channel.playlist_id {
                general.push(group_select.options_from(format!("{path}/groups?playlist_id={playlist_id}"), &[]));
            }
            if channel.custom_playlist_id.is_some() {
                general.push(group_title);
            }
        }
    }
    if !vod {
        general.push(
        Field::text("tvg_type", "TVG Type")
            .note("tvg-type")
            .placeholder(channel.and_then(|channel| channel.stream_type.as_deref()).unwrap_or_default())
            .info("Typically used to specify stream type, e.g.: \"live\", \"movies\", \"tvshows\", etc.")
            .help("Sent as the Xtream API stream_type (live, created_live or radio_streams for live channels), and as tvg-type in M3U playlists with \"Enable TVG Type Output\" turned on. Leave empty to use the provider type."),
        );
    }
    sections.push(FormSection::new(Some("General Settings"), general).columns(2));

    // URL Settings
    let mut urls = Vec::new();
    if is_custom {
        urls.push(Field::text("url", "URL"));
    } else {
        urls.push(
            Field::text("url", "Provider URL")
                .disabled(true)
                .info("The original URL from the provider. This is read-only and cannot be modified. This URL is automatically updated on Source sync."),
        );
        urls.push(
            Field::text("url_custom", "URL Override")
                .info("Override the provider URL with your own custom URL. This URL will be used instead of the provider URL.")
                .help("Leave empty to use provider URL."),
        );
    }
    if is_custom {
        urls.push(Field::text("logo_internal", "Logo").asset_picker().note("tvg-logo"));
    } else {
        urls.push(
            Field::text("logo_internal", "Provider Logo")
                .note("tvg-logo")
                .disabled(true)
                .info("The original logo from the provider. This is read-only and cannot be modified. This URL is automatically updated on Source sync."),
        );
        urls.push(
            Field::text("logo", "Logo Override").asset_picker()
                .note("tvg-logo")
                .info("Override the provider logo with your own custom logo. This logo will be used instead of the provider logo.")
                .help("Leave empty to use provider logo."),
        );
    }
    if !vod {
        urls.extend(catchup_fields(user, &path, is_custom, channel).await?);
    }
    if let Some(channel) = channel {
        urls.extend(proxy_url_fields(kind, channel).await?);
    }
    sections.push(FormSection::new(Some("URL Settings"), urls).columns(2));

    // Proxy Settings
    let playlist_proxied = match channel.and_then(|channel| channel.playlist_id) {
        Some(id) => Playlist::query()
            .find(id)
            .await?
            .is_some_and(|playlist| playlist.enable_proxy),
        None => false,
    };
    if user.can_use_proxy() {
        let mut fields = vec![
            Field::toggle("enable_proxy", "Enable Stream Proxy")
                .column_span_full()
                .disabled(playlist_proxied)
                .help(if playlist_proxied {
                    "Proxy is enabled on the parent playlist. All channels in this playlist are already proxied. You can still select a stream profile override below."
                } else {
                    "When enabled, this stream will be proxied through the application. This allows for better compatibility with various clients and enables features such as output format selection."
                }),
        ];
        if !vod {
            fields.push(
                Field::select(
                    "normalize_live_output",
                    "Normalize live MPEG-TS output",
                    [
                        ("1".to_owned(), "Enabled".to_owned()),
                        ("0".to_owned(), "Disabled".to_owned()),
                    ],
                )
                .column_span_full()
                .placeholder("Inherit global setting")
                .help("Inherit Settings → Proxy → Failover & Recovery, or explicitly enable/disable normalization for this channel. Uses the global CPU/VAAPI/QSV encoder. Only compatible live MPEG-TS inputs; ignored for VOD, HLS, DASH, catchup and Stream Profiles."),
            );
        }
        fields.push(
            Field::select("stream_profile_id", "Stream Profile", StreamProfile::choices(user.id).await?)
                .column_span_full()
                .visible_when("enable_proxy")
                .help(if vod {
                    "Transcode this channel using the selected profile. Overrides the playlist-level stream profile for this channel. Leave empty for direct stream proxying."
                } else {
                    "Transcode this channel using the selected profile. Takes priority over both the playlist-level stream profile (used by external clients) and the in-app player default (Settings → Proxy → In-App Player Transcoding). Leave empty to fall back to those defaults."
                }),
        );
        sections.push(FormSection::new(Some("Proxy Settings"), fields).columns(2));
    }

    // EPG Settings
    let epg_labels = match channel.and_then(|channel| channel.epg_channel_id) {
        Some(id) => match EpgChannel::query().find(id).await? {
            Some(epg_channel) => BTreeMap::from([(id.to_string(), epg_channel_label(&epg_channel).await?)]),
            None => BTreeMap::new(),
        },
        None => BTreeMap::new(),
    };
    let mut epg_fields = vec![
                Field::search_select("epg_channel_id", "EPG Channel", format!("{path}/epg-channels"), &[], epg_labels)
                    .single()
                    .help("Select an associated EPG channel for this channel."),
                Field::select(
                    "logo_type",
                    "Preferred Icon",
                    [
                        ("channel".to_owned(), "Channel".to_owned()),
                        ("epg".to_owned(), "EPG".to_owned()),
                    ],
                )
                .default("channel")
                .help("Prefer icon from channel or EPG."),
                Field::text("tvg_shift", "EPG Shift")
                    .note("tvg-shift")
                    .info("The \"tvg-shift\" attribute is used in your generated M3U playlist to shift the EPG (Electronic Program Guide) time for specific channels by a certain number of hours. This allows for adjusting the EPG data for individual channels rather than applying a global shift.")
                    .placeholder("0")
                    .help("Indicates the shift of the program schedule, use the values -2,-1,0,1,2,.. and so on."),
    ];
    if !vod {
        epg_fields.push(
                Field::select(
                    "aed_profile_id",
                    "AED Profile (Advanced EPG Dummy)",
                    AedProfile::choices(user.id).await?,
                )
                .placeholder("Inherit from group")
                .help("Override the group's AED profile for this channel. Only applies when no EPG channel is matched. Leave blank to inherit from group.")
        );
    }
    sections.push(FormSection::new(Some("EPG Settings"), epg_fields).columns(2));
    if vod {
        sections.extend(crate::http::handlers::ui::content::vods::form::sections(user, channel).await?);
    }

    // Failover Channels, which an AIOStreams channel manages itself
    let mut failover_ids = Vec::new();
    let mut failover_labels = BTreeMap::new();
    if let Some(channel) = channel {
        let failovers = ChannelFailover::query()
            .filter(ChannelFailover::channel_id.eq(channel.id))
            .order_by(ChannelFailover::sort.asc())
            .get()
            .await?;
        for failover in failovers {
            let id = failover.channel_failover_id.to_string();
            if let Some(failover_channel) = Channel::query().find(failover.channel_failover_id).await? {
                failover_labels.insert(id.clone(), channel_label(&failover_channel).await?);
            }
            failover_ids.push(id);
        }
    }
    if !aio {
        sections.push(FormSection::new(
            Some("Failover Channels"),
            vec![
                Field::search_select(
                    "failovers",
                    "Failover Channel",
                    format!("{path}/failover-channels"),
                    &["failovers"],
                    failover_labels,
                )
                .reorderable()
                .column_span_full()
                .placeholder("Add failover channel"),
            ],
        ));
    }

    let mut values = match channel {
        None => BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("can_merge".to_owned(), json!(true)),
            ("epg_map_enabled".to_owned(), json!(true)),
            ("probe_enabled".to_owned(), json!(true)),
            ("playlist_id".to_owned(), json!("")),
            ("custom_playlist_id".to_owned(), json!("")),
            ("group_id".to_owned(), json!("")),
            ("logo_type".to_owned(), json!("channel")),
            ("enable_proxy".to_owned(), json!(false)),
            ("catchup".to_owned(), json!(false)),
            ("catchup_channel_id".to_owned(), json!([])),
            ("epg_channel_id".to_owned(), json!([])),
            ("failovers".to_owned(), json!([])),
        ]),
        Some(channel) => {
            let id = |value: Option<i64>| json!(value.map(|id| id.to_string()));
            let listed = |value: Option<i64>| json!(value.map(|id| vec![id.to_string()]).unwrap_or_default());
            let normalize = channel
                .proxy_options
                .as_ref()
                .and_then(|options| options.get("normalize_live_output"))
                .filter(|value| !value.is_null())
                .map(|value| if crate::support::json::truthy(value) { "1" } else { "0" });
            BTreeMap::from([
                ("enabled".to_owned(), json!(channel.enabled.unwrap_or(false))),
                (
                    "sort".to_owned(),
                    json!(channel.sort.as_ref().map(|sort| decimal(sort).to_string())),
                ),
                ("can_merge".to_owned(), json!(channel.can_merge.unwrap_or(false))),
                ("epg_map_enabled".to_owned(), json!(channel.epg_map_enabled)),
                ("probe_enabled".to_owned(), json!(channel.probe_enabled)),
                ("title_custom".to_owned(), json!(channel.title_custom)),
                ("name_custom".to_owned(), json!(channel.name_custom)),
                ("stream_id_custom".to_owned(), json!(channel.stream_id_custom)),
                ("station_id".to_owned(), json!(channel.station_id)),
                ("channel".to_owned(), json!(channel_number_label(channel))),
                ("shift".to_owned(), json!(channel.shift)),
                ("group_id".to_owned(), id(channel.group_id)),
                ("group".to_owned(), json!(channel.group)),
                ("tvg_type".to_owned(), json!(channel.tvg_type)),
                ("url".to_owned(), json!(channel.url)),
                ("url_custom".to_owned(), json!(channel.url_custom)),
                ("logo_internal".to_owned(), json!(channel.logo_internal)),
                ("logo".to_owned(), json!(channel.logo)),
                ("catchup".to_owned(), json!(truthy(&channel.catchup))),
                ("catchup_source".to_owned(), json!(channel.catchup_source)),
                ("catchup_channel_id".to_owned(), listed(channel.catchup_channel_id)),
                // `formatStateUsing()`: on while the playlist proxies
                (
                    "enable_proxy".to_owned(),
                    json!(channel.enable_proxy || playlist_proxied),
                ),
                ("normalize_live_output".to_owned(), json!(normalize)),
                ("stream_profile_id".to_owned(), id(channel.stream_profile_id)),
                ("epg_channel_id".to_owned(), listed(channel.epg_channel_id)),
                ("logo_type".to_owned(), json!(channel.logo_type)),
                ("tvg_shift".to_owned(), json!(channel.tvg_shift)),
                ("aed_profile_id".to_owned(), id(channel.aed_profile_id)),
                ("failovers".to_owned(), json!(failover_ids)),
            ])
        }
    };
    if vod {
        // Only the fields the VOD form draws
        for live_only in [
            "sort",
            "epg_map_enabled",
            "probe_enabled",
            "tvg_type",
            "catchup",
            "catchup_source",
            "catchup_channel_id",
            "normalize_live_output",
            "aed_profile_id",
        ] {
            values.remove(live_only);
        }
        if let Some(channel) = channel {
            values.insert(
                "channel".to_owned(),
                json!(channel.channel.map(|number| number.to_string())),
            );
        }
        values.extend(crate::http::handlers::ui::content::vods::form::values(channel));
    }
    Ok(Form {
        url: if creating { kind.path().to_owned() } else { path },
        method: if creating { Method::Post } else { Method::Put },
        tabs: vec![FormTab::new("general", "General", sections)],
        values,
        submit_label: if creating { "Create" } else { "Save changes" }.to_owned(),
    }
    .rules_from::<ChannelForm>())
}

/// A live channel's catchup fields: a custom channel's own catchup and source, and the channel
/// it may borrow catchup from.
async fn catchup_fields(
    user: &User,
    path: &str,
    is_custom: bool,
    channel: Option<&Channel>,
) -> laravel::Result<Vec<Field>> {
    let mut fields = Vec::new();
    if is_custom {
        fields.push(Field::toggle("catchup", "Catchup"));
        fields.push(Field::text("catchup_source", "Catchup Source").visible_when("catchup"));
    }
    let catchup_labels = match channel.and_then(|channel| channel.catchup_channel_id) {
        Some(id) => match Channel::query()
            .filter(Channel::user_id.eq(user.id))
            .filter(Channel::id.eq(id))
            .first()
            .await?
        {
            Some(linked) => BTreeMap::from([(id.to_string(), channel_label(&linked).await?)]),
            None => BTreeMap::new(),
        },
        None => BTreeMap::new(),
    };
    fields.push(
        Field::search_select(
            "catchup_channel_id",
            "Catchup Channel",
            format!("{path}/catchup-channels"),
            &[],
            catchup_labels,
        )
        .single()
        .column_span(2)
        .placeholder("Search for a channel with catchup")
        .info("Serve catchup for this channel from another channel that supports it. Live playback still uses this channel's own stream.")
        .help("Optional. Takes priority over the Catchup Source and catchup failovers."),
    );
    Ok(fields)
}

/// A saved channel's proxy URLs: the proxy's (a live channel's only with the proxy integration
/// on) and, for a live channel, MediaFlow's.
async fn proxy_url_fields(kind: Kind, channel: &Channel) -> laravel::Result<Vec<Field>> {
    let mut fields = Vec::new();
    let settings = GeneralSettings::load().await?;
    if kind.vod() || proxy_integration_enabled() {
        let timezone = settings.timezone();
        let now = app_time::to_second(app_time::now(&timezone));
        let row = serde_json::Map::from_iter([
            ("id".to_owned(), json!(channel.id)),
            ("url".to_owned(), json!(channel.url)),
            ("url_custom".to_owned(), json!(channel.url_custom)),
            ("is_vod".to_owned(), json!(channel.is_vod)),
            ("user_id".to_owned(), json!(channel.user_id)),
            ("playlist_id".to_owned(), json!(channel.playlist_id)),
            ("custom_playlist_id".to_owned(), json!(channel.custom_playlist_id)),
            ("container_extension".to_owned(), json!(channel.container_extension)),
        ]);
        let proxy_url = crate::xtream::channel_proxy_url(&settings, &timezone, now, &row).await?;
        fields.push(
            Field::display("proxy_url", "Proxy URL", proxy_url.unwrap_or_default())
                .column_span(2)
                .info("Use m3u editor proxy to access this channel.")
                .help("m3u editor proxy url."),
        );
    }
    // `PlaylistService::mediaFlowProxyEnabled()`, then `getMediaFlowProxyUrl()`
    if !kind.vod() && settings.value("mediaflow_proxy_url").is_some() {
        let stream_url = channel.url_custom.clone().or_else(|| channel.url.clone());
        let environment = Environment::new(String::new(), settings.clone());
        fields.push(
            Field::display(
                "mediaflow_proxy_url",
                "MediaFlow Proxy URL",
                stream_url.map(|url| environment.media_flow_url(&url)).unwrap_or_default(),
            )
            .column_span(2)
            .info("Stream this channel through your MediaFlow Proxy instance. Uses /proxy/hls/manifest.m3u8 for HLS streams and /proxy/stream for all others.")
            .help("MediaFlow Proxy stream URL."),
        );
    }
    Ok(fields)
}

/// `"{name} [{epg}]"`.
async fn epg_channel_label(epg_channel: &EpgChannel) -> laravel::Result<String> {
    let epg = crate::models::Epg::query().find(epg_channel.epg_id).await?;
    Ok(format!(
        "{} [{}]",
        epg_channel.name,
        epg.map_or_else(|| "Unknown".to_owned(), |epg| epg.name)
    ))
}

/// The form's fields, each sent only while it's drawn and visible.
#[laravel::input]
#[validate(anyone, rules = Self::rules)]
pub struct ChannelForm {
    enabled: Sometimes<bool>,
    sort: Sometimes<Option<String>>,
    can_merge: Sometimes<bool>,
    epg_map_enabled: Sometimes<bool>,
    probe_enabled: Sometimes<bool>,
    playlist_id: Sometimes<Option<String>>,
    custom_playlist_id: Sometimes<Option<String>>,
    // A new custom channel's, which its edit form draws as `title_custom`
    #[validate(required, max_length(255), label = "Title")]
    title: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Title")]
    title_custom: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Name")]
    name_custom: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "ID")]
    stream_id_custom: Sometimes<Option<String>>,
    station_id: Sometimes<Option<String>>,
    channel: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Time Shift")]
    shift: Sometimes<Option<i64>>,
    group_id: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Group")]
    group: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "TVG Type")]
    tvg_type: Sometimes<Option<String>>,
    url: Sometimes<Option<String>>,
    url_custom: Sometimes<Option<String>>,
    logo_internal: Sometimes<Option<String>>,
    logo: Sometimes<Option<String>>,
    catchup: Sometimes<bool>,
    #[validate(url, label = "Catchup Source")]
    catchup_source: Sometimes<Option<String>>,
    catchup_channel_id: Sometimes<Vec<String>>,
    enable_proxy: Sometimes<bool>,
    #[validate(one_of(["0", "1"]), label = "Normalize live MPEG-TS output")]
    normalize_live_output: Sometimes<Option<String>>,
    stream_profile_id: Sometimes<Option<String>>,
    epg_channel_id: Sometimes<Vec<String>>,
    #[validate(required, one_of(["channel", "epg"]), label = "Preferred Icon")]
    logo_type: Sometimes<String>,
    tvg_shift: Sometimes<Option<String>>,
    aed_profile_id: Sometimes<Option<String>>,
    failovers: Sometimes<Vec<String>>,
    // The VOD's own fields (`vods::form`), its metadata flattened as `info_*`
    #[validate(max_length(10), label = "Container Extension")]
    pub(in crate::http::handlers::ui::content) container_extension: Sometimes<Option<String>>,
    #[validate(min_value(1000), max_value(9999), label = "Year")]
    pub(in crate::http::handlers::ui::content) year: Sometimes<Option<i64>>,
    pub(in crate::http::handlers::ui::content) rating: Sometimes<Option<String>>,
    pub(in crate::http::handlers::ui::content) rating_5based: Sometimes<Option<String>>,
    pub(in crate::http::handlers::ui::content) stream_file_setting_id: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Location Override")]
    pub(in crate::http::handlers::ui::content) sync_location: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Title (Info)")]
    pub(in crate::http::handlers::ui::content) info_name: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Original Title")]
    pub(in crate::http::handlers::ui::content) info_o_name: Sometimes<Option<String>>,
    #[validate(max_length(20), label = "Release Date")]
    pub(in crate::http::handlers::ui::content) info_release_date: Sometimes<Option<String>>,
    #[validate(max_length(20), label = "Release Date (Alt)")]
    pub(in crate::http::handlers::ui::content) info_releasedate: Sometimes<Option<String>>,
    #[validate(max_length(20), label = "Duration")]
    pub(in crate::http::handlers::ui::content) info_duration: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Genre")]
    pub(in crate::http::handlers::ui::content) info_genre: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Country")]
    pub(in crate::http::handlers::ui::content) info_country: Sometimes<Option<String>>,
    #[validate(max_length(10), label = "Age Rating")]
    pub(in crate::http::handlers::ui::content) info_age: Sometimes<Option<String>>,
    #[validate(max_length(10), label = "MPAA Rating")]
    pub(in crate::http::handlers::ui::content) info_mpaa_rating: Sometimes<Option<String>>,
    #[validate(max_length(500), label = "YouTube Trailer")]
    pub(in crate::http::handlers::ui::content) info_youtube_trailer: Sometimes<Option<String>>,
    #[validate(max_length(1000), label = "Director")]
    pub(in crate::http::handlers::ui::content) info_director: Sometimes<Option<String>>,
    #[validate(max_length(2000), label = "Actors")]
    pub(in crate::http::handlers::ui::content) info_actors: Sometimes<Option<String>>,
    #[validate(max_length(2000), label = "Cast")]
    pub(in crate::http::handlers::ui::content) info_cast: Sometimes<Option<String>>,
    #[validate(max_length(2000), label = "Description")]
    pub(in crate::http::handlers::ui::content) info_description: Sometimes<Option<String>>,
    #[validate(max_length(5000), label = "Plot")]
    pub(in crate::http::handlers::ui::content) info_plot: Sometimes<Option<String>>,
    #[validate(url, max_length(500), label = "Kinopoisk URL")]
    pub(in crate::http::handlers::ui::content) info_kinopoisk_url: Sometimes<Option<String>>,
    #[validate(url, max_length(500), label = "Cover Image (Large)")]
    pub(in crate::http::handlers::ui::content) info_cover_big: Sometimes<Option<String>>,
    #[validate(url, max_length(500), label = "Movie Image")]
    pub(in crate::http::handlers::ui::content) info_movie_image: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Duration (Seconds)")]
    pub(in crate::http::handlers::ui::content) info_duration_secs: Sometimes<Option<i64>>,
    #[validate(min_value(0), label = "Episode Runtime")]
    pub(in crate::http::handlers::ui::content) info_episode_run_time: Sometimes<Option<i64>>,
    #[validate(min_value(0), label = "Bitrate")]
    pub(in crate::http::handlers::ui::content) info_bitrate: Sometimes<Option<i64>>,
    #[validate(min_value(0), label = "Kinopoisk Rating Count")]
    pub(in crate::http::handlers::ui::content) info_rating_count_kinopoisk: Sometimes<Option<i64>>,
    #[validate(min_value(0), label = "TMDB ID")]
    pub(in crate::http::handlers::ui::content) info_tmdb_id: Sometimes<Option<i64>>,
    #[validate(each(url, max_length(500)), label = "Image URL")]
    pub(in crate::http::handlers::ui::content) info_backdrop_path: Sometimes<Vec<String>>,
    #[validate(each(max_length(100)), label = "Language")]
    pub(in crate::http::handlers::ui::content) info_subtitles: Sometimes<Vec<String>>,
}

impl ChannelForm {
    /// A new channel needs its title even when the request leaves it out (an edit draws
    /// `title_custom` instead).
    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        Ok(if request.route_as::<i64>("record").is_err() {
            rules.checked_when_missing("title")
        } else {
            rules
        })
    }
}

/// The columns a save writes, and the failovers it syncs.
pub(in crate::http::handlers::ui::content) struct Changes {
    values: db::Values,
    dirty: Vec<&'static str>,
    failovers: Option<Vec<i64>>,
    custom_playlist_id: Option<i64>,
    /// The picked group's stream profile, which a new channel inherits.
    group_profile: Option<i64>,
}

impl Changes {
    pub(in crate::http::handlers::ui::content) fn set<T: PartialEq + db::IntoExpr>(
        &mut self,
        column: &'static str,
        value: T,
        current: T,
    ) {
        if value != current {
            self.values = std::mem::take(&mut self.values).set(column, value);
            self.dirty.push(column);
        }
    }
}

pub(in crate::http::handlers::ui::content) fn id_of(value: Option<String>) -> Option<i64> {
    value.and_then(|value| value.trim().parse().ok())
}

/// The form's values as the columns that change, once every check passes: nothing is saved
/// yet. `channel` is the one being edited, none while creating.
async fn prepare(
    user: &User,
    kind: Kind,
    channel: Option<&Channel>,
    mut input: ChannelForm,
) -> laravel::Result<Changes> {
    let blank = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
    let mut changes = Changes {
        values: db::Values::new(),
        dirty: Vec::new(),
        failovers: None,
        custom_playlist_id: None,
        group_profile: None,
    };
    let current = |read: fn(&Channel) -> Option<String>| channel.and_then(read);
    // The VOD's own sections, while the input is whole
    if kind.vod() {
        crate::http::handlers::ui::content::vods::form::prepare(user, channel, &mut input, &mut changes).await?;
    }

    if let Sometimes::Present(enabled) = input.enabled {
        changes.set(
            "enabled",
            enabled,
            channel.map_or(!enabled, |channel| channel.enabled.unwrap_or(false)),
        );
    }
    if let Sometimes::Present(sort) = input.sort {
        let sort = match blank(sort).map(|sort| numeric(&sort, "Sort Order", true)) {
            None => None,
            Some(Ok(sort)) => Some(sort),
            Some(Err(message)) => invalid!(sort => message),
        };
        changes.set(
            "sort",
            sort,
            channel.and_then(|channel| channel.sort.as_ref().map(decimal)),
        );
    }
    // An AIOStreams channel's merge and probe switches are locked
    let aio = channel.is_some_and(|channel| channel.aio_integration_id.is_some());
    for (column, value, current) in [
        (
            "can_merge",
            input.can_merge,
            channel.map(|channel| channel.can_merge.unwrap_or(false)),
        ),
        (
            "epg_map_enabled",
            input.epg_map_enabled,
            channel.map(|channel| channel.epg_map_enabled),
        ),
        (
            "probe_enabled",
            input.probe_enabled,
            channel.map(|channel| channel.probe_enabled),
        ),
    ] {
        if aio && column != "epg_map_enabled" {
            continue;
        }
        if let Sometimes::Present(value) = value {
            changes.set(column, value, current.unwrap_or(!value));
        }
    }

    // While creating: one of a playlist or a custom playlist (`requiredWithout`)
    let mut playlist_id = channel.and_then(|channel| channel.playlist_id);
    if channel.is_none() {
        playlist_id = match input.playlist_id {
            Sometimes::Present(id) => id_of(id),
            Sometimes::Missing => None,
        };
        let custom_playlist_id = match input.custom_playlist_id {
            Sometimes::Present(id) => id_of(id),
            Sometimes::Missing => None,
        };
        match (playlist_id, custom_playlist_id) {
            (None, None) => invalid!(playlist_id => lang::get!("Playlist is required if not using a custom playlist.")),
            (Some(id), _) => {
                // `exists:playlists,id`, the user's own
                let owned = Playlist::query()
                    .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user.id))
                    .count()
                    .await?
                    > 0;
                if !owned {
                    invalid!(playlist_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Playlist")));
                }
                changes.set("playlist_id", Some(id), None);
            }
            (None, Some(id)) => {
                let owned = OutputCustomPlaylist::query()
                    .filter(OutputCustomPlaylist::id.eq(id) & OutputCustomPlaylist::user_id.eq(user.id))
                    .count()
                    .await?
                    > 0;
                if !owned {
                    invalid!(custom_playlist_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Custom Playlist")));
                }
                changes.set("custom_playlist_id", Some(id), None);
                changes.custom_playlist_id = Some(id);
            }
        }
        changes.set("title", blank(input.title.present().cloned().flatten()), None);
    }

    for (column, value, current) in [
        (
            "title_custom",
            input.title_custom,
            current(|channel| channel.title_custom.clone()),
        ),
        (
            "name_custom",
            input.name_custom,
            current(|channel| channel.name_custom.clone()),
        ),
        (
            "stream_id_custom",
            input.stream_id_custom,
            current(|channel| channel.stream_id_custom.clone()),
        ),
        ("tvg_type", input.tvg_type, current(|channel| channel.tvg_type.clone())),
        (
            "url_custom",
            input.url_custom,
            current(|channel| channel.url_custom.clone()),
        ),
        ("logo", input.logo, current(|channel| channel.logo.clone())),
        (
            "catchup_source",
            input.catchup_source,
            current(|channel| channel.catchup_source.clone()),
        ),
    ] {
        if let Sometimes::Present(value) = value {
            changes.set(column, blank(value), current);
        }
    }
    // The provider's URL and logo are only a custom channel's to change (`dehydrated()`)
    let is_custom = channel.is_none_or(|channel| channel.is_custom.unwrap_or(false));
    if is_custom {
        for (column, value, current) in [
            ("url", input.url, current(|channel| channel.url.clone())),
            (
                "logo_internal",
                input.logo_internal,
                current(|channel| channel.logo_internal.clone()),
            ),
        ] {
            if let Sometimes::Present(value) = value {
                changes.set(column, blank(value), current);
            }
        }
        if let Sometimes::Present(catchup) = input.catchup {
            // A toggle on a text column, as PDO binds a bool
            let catchup = Some(if catchup { "1" } else { "0" }.to_owned());
            changes.set("catchup", catchup, current(|channel| channel.catchup.clone()));
        }
    }
    if let Sometimes::Present(station_id) = input.station_id {
        let station_id = blank(station_id);
        if let Some(Err(message)) = station_id.as_deref().map(|id| numeric(id, "Station ID", true)) {
            invalid!(station_id => message);
        }
        changes.set("station_id", station_id, current(|channel| channel.station_id.clone()));
    }
    if kind.vod()
        && let Sometimes::Present(number) = std::mem::replace(&mut input.channel, Sometimes::Missing)
    {
        // `integer`, `min:0`
        let number = match blank(number) {
            None => None,
            Some(number) => match number.trim().parse::<i64>() {
                Ok(number) if number >= 0 => Some(number),
                Ok(_) => {
                    invalid!(channel => lang::get!("The :attribute field must be at least :min.", attribute = lang::get!("Channel No."), min = "0"))
                }
                Err(_) => {
                    invalid!(channel => lang::get!("The :attribute field must be an integer.", attribute = lang::get!("Channel No.")))
                }
            },
        };
        changes.set(
            "channel",
            number,
            channel.and_then(|channel| channel.channel.map(i64::from)),
        );
    }
    if let Sometimes::Present(number) = input.channel {
        // `ChannelNumber::PATTERN`, then `ChannelNumber::parse()`
        let number = blank(number);
        if let Some(number) = number.as_deref()
            && !valid_channel_number(number)
        {
            invalid!(channel => lang::get!("Use a whole number, or a sub-channel like 5.1."));
        }
        let (major, minor) = channel_number(number.map(Value::String).as_ref());
        changes.set(
            "channel",
            major,
            channel.and_then(|channel| channel.channel.map(i64::from)),
        );
        changes.set(
            "channel_minor",
            minor,
            channel.and_then(|channel| channel.channel_minor.map(i64::from)),
        );
    }
    if let Sometimes::Present(shift) = input.shift {
        // `createCustomChannel()`: an empty shift is 0
        let shift = if channel.is_none() {
            Some(shift.unwrap_or(0))
        } else {
            shift
        };
        changes.set("shift", shift, channel.and_then(|channel| channel.shift.map(i64::from)));
    } else if channel.is_none() {
        changes.set("shift", Some(0_i64), None);
    }
    if let Sometimes::Present(shift) = input.tvg_shift {
        let shift = blank(shift);
        if let Some(Err(message)) = shift.as_deref().map(|shift| numeric(shift, "EPG Shift", false)) {
            invalid!(tvg_shift => message);
        }
        changes.set("tvg_shift", shift, current(|channel| channel.tvg_shift.clone()));
    }

    // The group: one of the playlist's live groups, named into `group`; a custom playlist's
    // channel takes a group title instead
    if let Sometimes::Present(group_id) = input.group_id
        && let Some(playlist_id) = playlist_id
    {
        let group_id = id_of(group_id);
        let group = match group_id {
            Some(id) => {
                let group = Group::query()
                    .filter(Group::id.eq(id) & Group::playlist_id.eq(playlist_id) & Group::user_id.eq(user.id))
                    .filter(Group::deleted_at.is_null())
                    .first()
                    .await?;
                // Only a group of the form's own kind (a null type is a live group)
                group.filter(|group| match kind {
                    Kind::Live => group.kind.as_deref().is_none_or(|kind| kind == "live"),
                    Kind::Vod => group.kind.as_deref() == Some("vod"),
                })
            }
            None => None,
        };
        if group_id.is_some() && group.is_none() {
            invalid!(group_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Group")));
        }
        // ChannelObserver::saving(): never a merged group
        if group.as_ref().is_some_and(|group| group.is_merged) {
            invalid!(group_id => MERGED_GROUP.to_owned());
        }
        changes.group_profile = group.as_ref().and_then(|group| group.stream_profile_id);
        if group_id != channel.and_then(|channel| channel.group_id) {
            changes.set("group_id", group_id, channel.and_then(|channel| channel.group_id));
            changes.set(
                "group",
                group.and_then(|group| group.name),
                current(|channel| channel.group.clone()),
            );
        }
    }
    if let Sometimes::Present(group) = input.group {
        changes.set("group", blank(group), current(|channel| channel.group.clone()));
    }

    if let Sometimes::Present(linked) = input.catchup_channel_id {
        let linked = id_of(linked.into_iter().next());
        let current_link = channel.and_then(|channel| channel.catchup_channel_id);
        // An unchanged link isn't checked again
        if let Some(id) = linked
            && Some(id) != current_link
            && !catchup_candidates(user, channel)
                .filter(Channel::id.eq(id))
                .count()
                .await
                .map(|count| count > 0)?
        {
            invalid!(catchup_channel_id => lang::get!("Choose one of your live channels that supports catchup."));
        }
        changes.set("catchup_channel_id", linked, current_link);
    }

    if let Sometimes::Present(enable_proxy) = input.enable_proxy {
        // A new channel's column defaults to off
        changes.set(
            "enable_proxy",
            enable_proxy,
            channel.is_some_and(|channel| channel.enable_proxy),
        );
    }
    if let Sometimes::Present(normalize) = input.normalize_live_output {
        // Merged into the channel's other proxy options
        let current_options = channel.and_then(|channel| channel.proxy_options.clone());
        let mut options = current_options
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        options["normalize_live_output"] = match blank(normalize).as_deref() {
            None => Value::Null,
            Some(value) => json!(value == "1"),
        };
        changes.set("proxy_options", Some(options), current_options);
    }
    if let Sometimes::Present(profile) = input.stream_profile_id {
        let profile = id_of(profile);
        if let Some(id) = profile
            && StreamProfile::query()
                .filter(StreamProfile::id.eq(id) & StreamProfile::user_id.eq(user.id))
                .count()
                .await?
                == 0
        {
            invalid!(stream_profile_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Stream Profile")));
        }
        changes.set(
            "stream_profile_id",
            profile,
            channel.and_then(|channel| channel.stream_profile_id),
        );
    }
    if let Sometimes::Present(epg_channel) = input.epg_channel_id {
        let epg_channel = id_of(epg_channel.into_iter().next());
        if let Some(id) = epg_channel
            && EpgChannel::query()
                .filter(EpgChannel::id.eq(id) & EpgChannel::user_id.eq(user.id))
                .count()
                .await?
                == 0
        {
            invalid!(epg_channel_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("EPG Channel")));
        }
        changes.set(
            "epg_channel_id",
            epg_channel,
            channel.and_then(|channel| channel.epg_channel_id),
        );
    }
    if let Sometimes::Present(logo_type) = input.logo_type {
        changes.set(
            "logo_type",
            Some(logo_type),
            current(|channel| channel.logo_type.clone()),
        );
    } else if channel.is_none() {
        changes.set("logo_type", Some("channel".to_owned()), None);
    }
    if let Sometimes::Present(profile) = input.aed_profile_id {
        let profile = id_of(profile);
        if let Some(id) = profile
            && !AedProfile::owned_by(id, user.id).await?
        {
            invalid!(aed_profile_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("AED Profile (Advanced EPG Dummy)")));
        }
        changes.set(
            "aed_profile_id",
            profile,
            channel.and_then(|channel| channel.aed_profile_id),
        );
    }
    if !aio && let Sometimes::Present(failovers) = input.failovers {
        // `distinct()`, the user's own channels
        let ids: Vec<i64> = failovers.into_iter().filter_map(|id| id.parse().ok()).collect();
        let mut seen = std::collections::HashSet::new();
        if ids.iter().any(|id| !seen.insert(*id)) {
            invalid!(failovers => lang::get!("The :attribute field has a duplicate value.", attribute = lang::get!("Failover Channel")));
        }
        let owned = Channel::query()
            .filter(Channel::user_id.eq(user.id))
            .filter(Channel::id.is_in(ids.clone()))
            .count()
            .await?;
        if owned != ids.len() as u64 {
            invalid!(failovers => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Failover Channel")));
        }
        changes.failovers = Some(ids);
    }
    Ok(changes)
}

/// `catchupChannelCandidates()`: the user's live channels with catchup of their own, other than
/// this one.
fn catchup_candidates(user: &User, channel: Option<&Channel>) -> db::Builder<Channel> {
    let mut query = Channel::query()
        .filter(Channel::user_id.eq(channel.and_then(|channel| channel.user_id).unwrap_or(user.id)))
        .filter(Channel::is_vod.eq(false))
        .filter(Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::catchup.is_not_null())
        .filter(Channel::catchup.is_not_in(["", "0"]));
    if let Some(channel) = channel {
        query = query.filter(Channel::id.ne(channel.id));
    }
    query
}

/// The failovers in their order (the repeater's `orderColumn('sort')`), replacing the old ones.
async fn sync_failovers(user: &User, channel_id: i64, ids: &[i64]) -> laravel::Result<()> {
    let now = fresh_timestamp().await?;
    let existing = ChannelFailover::query()
        .filter(ChannelFailover::channel_id.eq(channel_id))
        .order_by(ChannelFailover::sort.asc())
        .order_by(ChannelFailover::id.asc())
        .get()
        .await?;
    // A changed list is the user's from here on, which the auto-merge doesn't clean up
    let edited = !existing
        .iter()
        .map(|failover| failover.channel_failover_id)
        .eq(ids.iter().copied());
    // The relationship repeater deletes the items taken out and saves the rest in order
    let kept: Vec<i64> = existing
        .iter()
        .filter(|failover| !ids.contains(&failover.channel_failover_id))
        .map(|failover| failover.id)
        .collect();
    if !kept.is_empty() {
        ChannelFailover::query()
            .filter(ChannelFailover::id.is_in(kept))
            .delete()
            .await?;
    }
    for (index, failover_id) in ids.iter().enumerate() {
        let sort = index as i32 + 1;
        match existing
            .iter()
            .find(|failover| failover.channel_failover_id == *failover_id)
        {
            Some(failover)
                if failover.sort == Some(sort)
                    && !(edited && (failover.auto_merge_playlist_id.is_some() || failover.origin_unknown)) => {}
            Some(failover) => {
                let owner = failover.auto_merge_playlist_id.filter(|_| !edited);
                ChannelFailover::query()
                    .filter(ChannelFailover::id.eq(failover.id))
                    .update_values(
                        db::Values::new()
                            .set("sort", sort)
                            .set("auto_merge_playlist_id", owner)
                            .set("origin_unknown", failover.origin_unknown && !edited)
                            .set("updated_at", now),
                    )
                    .await?;
            }
            None => {
                create!(ChannelFailover {
                    user_id: user.id,
                    channel_id,
                    channel_failover_id: *failover_id,
                    sort: Some(sort),
                    created_at: Some(now),
                    updated_at: Some(now),
                })
                .await?;
            }
        }
    }
    Ok(())
}

/// Save the edit (`EditAction`), then the model hooks: the EPG cache cleared for a changed EPG
/// channel or AED profile, and the Plex DVR lineup synced for a changed enabled state.
pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ChannelForm>,
) -> laravel::Result<Redirect> {
    update_kind(&user, Kind::Live, id, input).await
}

pub(in crate::http::handlers::ui::content) async fn update_kind(
    user: &User,
    kind: Kind,
    id: i64,
    input: ChannelForm,
) -> laravel::Result<Redirect> {
    let channel = find(user, kind, id).await?;
    let changes = prepare(user, kind, Some(&channel), input).await?;
    if !changes.dirty.is_empty() {
        if kind == Kind::Live && changes.dirty.contains(&"can_merge") {
            let values = changes.values.set("updated_at", fresh_timestamp().await?);
            crate::playlist::channels::manual_merge(&[channel.id], values, None).await?;
        } else {
            super::save(&channel, changes.values).await?;
        }
        if changes
            .dirty
            .iter()
            .any(|column| matches!(*column, "epg_channel_id" | "aed_profile_id"))
        {
            clear_cache_for_channel_ids(&[channel.id]).await?;
        }
        if changes.dirty.contains(&"enabled") {
            SyncPlexDvr::queue_if_configured(None, "channel_observer").await?;
        }
    }
    if let Some(failovers) = changes.failovers {
        sync_failovers(user, channel.id, &failovers).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// Create the custom channel (`createCustomChannel()`): the user's, marked custom, with the
/// group's stream profile (`ChannelObserver::creating()`), then attached to its custom
/// playlist. On to its edit page, or, from a sheet, back to the page under it.
pub async fn store(user: Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    store_kind(&user, Kind::Live, &request).await
}

pub(in crate::http::handlers::ui::content) async fn store_kind(
    user: &User,
    kind: Kind,
    request: &Request,
) -> laravel::Result<Redirect> {
    let input: ChannelForm = request.validate().await?;
    let mut changes = prepare(user, kind, None, input).await?;
    let now = fresh_timestamp().await?;
    let mut values = std::mem::take(&mut changes.values)
        .set("user_id", user.id)
        .set("is_custom", true)
        .set("uuid", laravel::str::uuid7().to_string())
        .set("created_at", now)
        .set("updated_at", now);
    if kind.vod() {
        values = values.set("is_vod", true);
    }
    if !changes.dirty.contains(&"stream_profile_id")
        && let Some(profile) = changes.group_profile
    {
        values = values.set("stream_profile_id", profile);
    }
    let id = db::table("channels").insert_get_id(values, "id").await?;
    if let Some(custom_playlist_id) = changes.custom_playlist_id {
        // `syncWithoutDetaching()`
        db::table("channel_custom_playlist")
            .insert(
                db::Values::new()
                    .set("channel_id", id)
                    .set("custom_playlist_id", custom_playlist_id),
            )
            .await?;
    }
    if let Some(failovers) = changes.failovers {
        sync_failovers(user, id, &failovers).await?;
    }
    toast("success", "Created", None)?;
    if from_slide_over(request) {
        return Ok(Redirect::back());
    }
    Ok(Redirect::to(format!("{}/{id}/edit", kind.path())))
}

/// Delete a custom channel, and the AIOStreams failover clones it leaves behind
/// (`ChannelObserver::deleting()`).
pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, Kind::Live, id).await?;
    laravel::abort_unless(channel.is_custom.unwrap_or(false), 403)?;
    crate::playlist::channels::delete(&[channel.id]).await?;
    toast("success", "Deleted", None)?;
    // Back to the page it was deleted from, unless that was its own (`?to=index`), as a VOD's
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}

#[laravel::query]
pub struct GroupsQuery {
    playlist_id: Option<String>,
}

/// The group select's options: the playlist's named live groups a channel can join
/// (`assignableTarget()`, a null type counting as live).
pub async fn groups(user: Authenticated<User>, Query(query): Query<GroupsQuery>) -> laravel::Result<Json<Vec<Choice>>> {
    group_choices(&user, Kind::Live, query).await
}

/// The group select's options for a kind: a VOD's are the playlist's VOD groups.
pub(in crate::http::handlers::ui::content) async fn group_choices(
    user: &User,
    kind: Kind,
    query: GroupsQuery,
) -> laravel::Result<Json<Vec<Choice>>> {
    let Some(playlist_id) = id_of(query.playlist_id) else {
        return Ok(Json(Vec::new()));
    };
    let groups = Group::query()
        .filter(Group::user_id.eq(user.id))
        .filter(Group::playlist_id.eq(playlist_id))
        .filter(Group::is_merged.eq(false))
        .filter(match kind {
            Kind::Live => db::any([Group::kind.eq("live"), Group::kind.is_null()]),
            Kind::Vod => db::any([Group::kind.eq("vod")]),
        })
        .filter(Group::deleted_at.is_null())
        .filter(Group::name.is_not_null())
        .get()
        .await?;
    Ok(Json(
        groups
            .iter()
            .map(|group| Choice::new(&group.id.to_string(), group.name.as_deref().unwrap_or_default()))
            .collect(),
    ))
}

#[laravel::query]
pub struct Search {
    search: Option<String>,
    #[serde(default)]
    failovers: Vec<String>,
}

impl Search {
    fn term(&self) -> Option<&str> {
        self.search.as_deref().map(str::trim).filter(|term| !term.is_empty())
    }
}

/// The EPG Channel select's search: the user's EPG channels by name, display name or ID.
pub async fn epg_channels(
    user: Authenticated<User>,
    Query(query): Query<Search>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let Some(term) = query.term() else {
        return Ok(Json(Vec::new()));
    };
    let channels = EpgChannel::query()
        .filter(EpgChannel::user_id.eq(user.id))
        .filter(db::any(
            ["name", "display_name", "channel_id"].map(|column| col(column).contains(term)),
        ))
        .limit(50)
        .get()
        .await?;
    let mut choices = Vec::with_capacity(channels.len());
    for channel in &channels {
        choices.push(Choice::new(&channel.id.to_string(), &epg_channel_label(channel).await?));
    }
    Ok(Json(choices))
}

/// The Catchup Channel select's search (`catchupChannelOptions()`).
pub async fn catchup_channels(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Query(query): Query<Search>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let channel = find_or_new(&user, Kind::Live, &record).await?;
    let Some(term) = query.term() else {
        return Ok(Json(Vec::new()));
    };
    let channels = catchup_candidates(&user, channel.as_ref())
        .filter(db::any(
            ["title", "title_custom", "name", "name_custom"].map(|column| col(column).contains(term)),
        ))
        .limit(50)
        .get()
        .await?;
    let mut choices = Vec::with_capacity(channels.len());
    for channel in &channels {
        choices.push(Choice::new(&channel.id.to_string(), &channel_label(channel).await?));
    }
    Ok(Json(choices))
}

/// The Failover Channel select's search: the user's channels, less the picked ones and this one.
pub async fn failover_channels(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Query(query): Query<Search>,
) -> laravel::Result<Json<Vec<Choice>>> {
    failover_choices(&user, Kind::Live, &record, query).await
}

pub(in crate::http::handlers::ui::content) async fn failover_choices(
    user: &User,
    kind: Kind,
    record: &str,
    query: Search,
) -> laravel::Result<Json<Vec<Choice>>> {
    let channel = find_or_new(user, kind, record).await?;
    let Some(term) = query.term() else {
        return Ok(Json(Vec::new()));
    };
    let mut excluded: Vec<i64> = query.failovers.iter().filter_map(|id| id.parse().ok()).collect();
    if let Some(channel) = &channel {
        excluded.push(channel.id);
    }
    let channels = Channel::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::id.is_not_in(excluded))
        .filter(db::any(
            [
                "title",
                "title_custom",
                "name",
                "name_custom",
                "stream_id",
                "stream_id_custom",
            ]
            .map(|column| col(column).contains(term)),
        ))
        .limit(50)
        .get()
        .await?;
    let mut choices = Vec::with_capacity(channels.len());
    for channel in &channels {
        choices.push(Choice::new(&channel.id.to_string(), &channel_label(channel).await?));
    }
    Ok(Json(choices))
}
