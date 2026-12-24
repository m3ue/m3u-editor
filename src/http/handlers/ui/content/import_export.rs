//! Import Channels and Export Channels on the Live Channels and VOD lists: Filament's
//! `ImportAction` over `ChannelImporter` and `ExportAction` over `ChannelExporter`, as CSV.
//!
//! An import updates the source's channels its rows name (by name and group, `resolveRecord()`),
//! setting their channel number and enabled state; a row naming no channel is skipped, and a row
//! that fails its column rules is counted as failed. An export downloads the source's enabled
//! channels with the same columns.

use laravel::auth::Authenticated;
use laravel::http::{HeaderValue, Streamed, UploadedFile, header};
use laravel::prelude::*;

use super::merge::Content;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Field, Icon, toast};
use crate::models::{Channel, Playlist, User};
use crate::support::{csv, numbers, strings};
use laravel::lang;

/// The columns an import maps and an export writes, in order.
const COLUMNS: [&str; 4] = ["name", "group", "channel", "enabled"];

/// "Import Channels": the source and its CSV file.
pub fn import_action(url: String, playlists: &[(String, String)]) -> Action {
    Action::post("import", "Import Channels", url)
        .icon(Icon::Download)
        .confirm(
            "Import Channels",
            Some("Import channels from a CSV file with name, group, channel and enabled columns. Each row updates the channel of that name and group."),
            "Import",
        )
        .field(
            Field::select("playlist", "Source", playlists.to_vec())
                .help("Select the source this import is associated with."),
        )
        .field(Field::file("file", "File", &[".csv", "text/csv", "text/plain"]))
        .rules_from::<ImportForm>()
}

/// "Export Channels": the source whose enabled channels download.
pub fn export_action(url: String, playlists: &[(String, String)]) -> Action {
    Action::link("export", "Export Channels", url)
        .icon(Icon::Upload)
        .confirm(
            "Export Channels",
            Some("Export channels to a CSV file. NOTE: Only enabled channels will be exported."),
            "Export",
        )
        .field(
            Field::select("playlist", "Source", playlists.to_vec())
                .help("Select the source you would like to export channels for."),
        )
        .rules_from::<ExportQuery>()
}

#[laravel::input]
#[validate(anyone)]
pub struct ImportForm {
    #[validate(required, label = "Source")]
    playlist: Option<i64>,
    #[validate(required, extensions("csv", "txt"), label = "File")]
    file: Option<UploadedFile>,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ExportQuery {
    #[validate(required, label = "Source")]
    playlist: Option<i64>,
}

pub async fn import_live(user: Authenticated<User>, Valid(input): Valid<ImportForm>) -> laravel::Result<Redirect> {
    import(&user, input, Content::Live).await
}

pub async fn import_vod(user: Authenticated<User>, Valid(input): Valid<ImportForm>) -> laravel::Result<Redirect> {
    import(&user, input, Content::Vod).await
}

pub async fn export_live(user: Authenticated<User>, Query(query): Query<ExportQuery>) -> laravel::Result<Response> {
    export(&user, query, Content::Live).await
}

pub async fn export_vod(user: Authenticated<User>, Query(query): Query<ExportQuery>) -> laravel::Result<Response> {
    export(&user, query, Content::Vod).await
}

async fn source(user: &User, id: Option<i64>) -> laravel::Result<Playlist> {
    Playlist::query()
        .filter(Playlist::id.eq(id.unwrap_or_default()) & Playlist::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)
}

async fn import(user: &User, input: ImportForm, content: Content) -> laravel::Result<Redirect> {
    let playlist = source(user, input.playlist).await?;
    let Some(file) = input.file else {
        laravel::validation::invalid!(file => lang::get!("The :attribute field is required.", attribute = lang::get!("File")));
    };
    let text = String::from_utf8_lossy(&file.bytes().await?).into_owned();
    let mut rows = csv::parse(&text).into_iter();
    let header: Vec<String> = rows
        .next()
        .unwrap_or_default()
        .iter()
        .map(|name| name.trim().to_lowercase())
        .collect();
    // `requiredMapping()`: every column has to be in the file
    let Some(positions) = COLUMNS
        .iter()
        .map(|column| header.iter().position(|name| name == column))
        .collect::<Option<Vec<usize>>>()
    else {
        laravel::validation::invalid!(file => lang::get!("The file needs name, group, channel and enabled columns."));
    };

    let now = fresh_timestamp().await?;
    let (mut imported, mut failed) = (0u64, 0u64);
    for row in rows {
        let value = |index: usize| row.get(positions[index]).map(|value| value.trim()).unwrap_or_default();
        let Some(record) = ImportRow::parse(value(0), value(1), value(2), value(3)) else {
            failed += 1;
            continue;
        };
        let Some(channel) = Channel::query()
            .filter(
                Channel::name.eq(record.name)
                    & Channel::group.eq(record.group)
                    & Channel::playlist_id.eq(playlist.id)
                    & Channel::is_vod.eq(content == Content::Vod),
            )
            .first()
            .await?
        else {
            continue;
        };
        Channel::query()
            .filter(Channel::id.eq(channel.id))
            .update_values(
                laravel::db::Values::new()
                    .set("channel", record.channel)
                    .set("enabled", record.enabled)
                    .set("updated_at", now),
            )
            .await?;
        imported += 1;
    }

    // `getCompletedNotificationBody()`
    let mut body = lang::choice!(
        imported as i64,
        "Your channel import has completed and :count row imported.",
        "Your channel import has completed and :count rows imported.",
        count = numbers::number_format(imported as f64, 0)
    );
    if failed > 0 {
        body.push(' ');
        body.push_str(&lang::choice!(
            failed as i64,
            ":count row failed to import.",
            ":count rows failed to import.",
            count = numbers::number_format(failed as f64, 0)
        ));
    }
    toast(
        if failed > 0 { "warning" } else { "success" },
        "Import completed",
        Some(&body),
    )?;
    Ok(Redirect::back())
}

/// A row that passes `ChannelImporter`'s column rules.
#[derive(Debug, PartialEq)]
struct ImportRow<'a> {
    name: &'a str,
    group: &'a str,
    channel: i32,
    enabled: bool,
}

impl<'a> ImportRow<'a> {
    /// `required|max:255` names and groups, a `required|numeric|min:0` channel number and a
    /// `required|boolean` enabled state (`1`, `0`, `true` or `false`).
    fn parse(name: &'a str, group: &'a str, channel: &str, enabled: &str) -> Option<Self> {
        let named = |value: &str| !value.is_empty() && value.chars().count() <= 255;
        if !named(name) || !named(group) {
            return None;
        }
        let channel: f64 = channel
            .parse()
            .ok()
            .filter(|number: &f64| number.is_finite() && *number >= 0.0)?;
        let enabled = match enabled {
            "1" | "true" => true,
            "0" | "false" => false,
            _ => return None,
        };
        Some(Self {
            name,
            group,
            channel: channel.min(f64::from(i32::MAX)) as i32,
            enabled,
        })
    }
}

async fn export(user: &User, query: ExportQuery, content: Content) -> laravel::Result<Response> {
    let playlist = source(user, query.playlist).await?;
    let channels = Channel::query()
        .filter(
            Channel::playlist_id.eq(playlist.id)
                & Channel::enabled.eq(true)
                & Channel::is_vod.eq(content == Content::Vod),
        )
        .order_by(Channel::id.asc())
        .get()
        .await?;

    let mut body = csv::line(&["Name", "Group", "Channel", "Enabled"]);
    for channel in &channels {
        body.push_str(&csv::line(&[
            channel.name.clone().unwrap_or_default(),
            channel.group.clone().unwrap_or_default(),
            channel.channel.map(|number| number.to_string()).unwrap_or_default(),
            if channel.enabled.unwrap_or_default() { "1" } else { "0" }.to_owned(),
        ]));
    }

    let filename = format!("channels-{}.csv", strings::slug(&playlist.name));
    let streamed = Streamed::new(futures_util::stream::once(async move { body })).content_type("text/csv");
    let mut response = Response::new(streamed);
    if let Ok(value) = HeaderValue::from_bytes(format!("attachment; filename=\"{filename}\"").as_bytes()) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::ImportRow;

    #[test]
    fn checks_rows_like_the_importer() {
        assert_eq!(
            ImportRow::parse("News", "Local", "5", "1"),
            Some(ImportRow {
                name: "News",
                group: "Local",
                channel: 5,
                enabled: true
            })
        );
        assert!(ImportRow::parse("News", "Local", "5", "false").is_some_and(|row| !row.enabled));
        for (name, group, channel, enabled) in [
            ("", "Local", "5", "1"),
            ("News", "", "5", "1"),
            ("News", "Local", "-1", "1"),
            ("News", "Local", "five", "1"),
            ("News", "Local", "5", "yes"),
        ] {
            assert_eq!(ImportRow::parse(name, group, channel, enabled), None);
        }
    }
}
