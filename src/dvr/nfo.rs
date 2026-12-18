//! `GenerateDvrNfo` with `NfoService`'s DVR methods: Kodi/Jellyfin/Plex `.nfo` sidecars for a
//! completed recording, written on its setting's disk. A series-shaped recording
//! (`DvrRecording::isTvContent()`) gets an `episodedetails` NFO next to its file and a
//! `tvshow.nfo` in its folder, anything else a `movie` NFO. A file already holding the same
//! bytes is left alone.

use std::sync::LazyLock;

use laravel::storage;
use serde_json::{Map, Value};

use super::recording::{Recording, Setting};
use crate::playlist::output::m3u::Environment;
use crate::playlist::strm_sync::{
    append_scalar, coalesce, empty, is_scalar, item_name, key, list_items, scalar_value, substr4, tmdb_image_url,
    xml_element,
};
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::{json, strings};

/// `GenerateDvrNfo::handle()`: nothing without the recording, its setting, the setting's
/// `generate_nfo_files` or a file. Failures are logged, never thrown (post-processing moves on).
pub async fn generate(recording_id: i64) -> laravel::Result<()> {
    let Some(recording) = Recording::query()
        .filter(Recording::id.eq(recording_id))
        .first()
        .await?
    else {
        tracing::warn!("GenerateDvrNfo: recording {recording_id} not found");
        return Ok(());
    };
    let Some(setting) = Setting::query()
        .filter(Setting::id.eq(recording.dvr_setting_id))
        .first()
        .await?
    else {
        tracing::debug!("GenerateDvrNfo: recording {recording_id} has no DvrSetting - skipping");
        return Ok(());
    };
    if !setting.generate_nfo_files {
        tracing::debug!("GenerateDvrNfo: NFO generation disabled for recording {recording_id}");
        return Ok(());
    }
    let Some(file_path) = recording.file_path.clone().filter(|path| !strings::falsy(path)) else {
        tracing::warn!("GenerateDvrNfo: recording {recording_id} has no file_path - skipping");
        return Ok(());
    };
    let disk = setting.disk();

    let series = match recording.is_tv_content().await {
        Ok(series) => series,
        Err(error) => {
            tracing::error!("GenerateDvrNfo: unexpected error for recording {recording_id}: {error}");
            return Ok(());
        }
    };
    // dvrImageUrl(): the direct URL when the proxy URL can't be made
    let environment = match setting.use_proxy {
        true => match GeneralSettings::load().await {
            Ok(settings) => Some(Environment::new(crate::support::url::console_root(), settings)),
            Err(error) => {
                tracing::warn!("NfoService: proxy URL generation failed, falling back to direct URL: {error}");
                None
            }
        },
        false => None,
    };
    let nfo = Nfo {
        recording: &recording,
        environment: environment.as_ref(),
    };

    if series {
        tracing::info!("GenerateDvrNfo: writing episode + tvshow NFO for recording {recording_id}");
        write(&disk, &nfo_path(&file_path), &nfo.episode()).await;
        write(&disk, &show_path(&file_path), &nfo.show()).await;
    } else {
        tracing::info!("GenerateDvrNfo: writing movie NFO for recording {recording_id}");
        write(&disk, &nfo_path(&file_path), &nfo.movie()).await;
    }
    Ok(())
}

/// `dvrNfoPath()`: the recording's file with its extension swapped for `.nfo`.
fn nfo_path(file_path: &str) -> String {
    static EXTENSION: LazyLock<Pattern> =
        LazyLock::new(|| Pattern::compile(r"/\.[A-Za-z0-9]+$/").expect("valid pattern"));
    EXTENSION
        .replace_all(file_path, ".nfo")
        .unwrap_or_else(|| format!("{file_path}.nfo"))
}

/// `rtrim(dirname($file_path), '/').'/tvshow.nfo'`
fn show_path(file_path: &str) -> String {
    let directory = match file_path.trim_end_matches('/').rfind('/') {
        Some(0) => "/",
        Some(at) => &file_path[..at],
        None => ".",
    };
    format!("{}/tvshow.nfo", directory.trim_end_matches('/'))
}

/// `writeDvrFile()`: skipped when the file already holds these bytes.
async fn write(disk: &str, path: &str, content: &str) {
    let outcome: laravel::Result<()> = async {
        let disk = storage::disk(disk)?;
        if disk.exists(path).await? && disk.get(path).await.is_ok_and(|existing| existing == content) {
            return Ok(());
        }
        disk.put(path, content).await
    }
    .await;
    if let Err(error) = outcome {
        tracing::error!("NfoService: Failed to write DVR NFO {path} on disk {disk}: {error}");
    }
}

/// `metaArray()`: a metadata key holding an array, else an empty one.
fn meta(metadata: &Value, name: &str) -> Value {
    match key(metadata, name) {
        Some(value @ (Value::Array(_) | Value::Object(_))) => value.clone(),
        _ => Value::Object(Map::new()),
    }
}

/// `getScalarValue($value) ?? $fallback`
fn scalar_or(value: Option<&Value>, fallback: &str) -> Value {
    scalar_value(value)
        .filter(|value| !value.is_null())
        .unwrap_or_else(|| Value::String(fallback.into()))
}

/// `mb_substr($value, 0, 300)`
fn outline(value: &str) -> Value {
    Value::String(value.chars().take(300).collect())
}

struct Nfo<'a> {
    recording: &'a Recording,
    /// The logo proxy when the setting has `use_proxy`.
    environment: Option<&'a Environment>,
}

impl Nfo<'_> {
    fn metadata(&self) -> &Value {
        self.recording.metadata.as_ref().unwrap_or(&Value::Null)
    }

    fn title(&self) -> Value {
        Value::String(self.recording.title.clone())
    }

    fn optional(value: Option<&String>) -> Option<Value> {
        value.map(|value| Value::String(value.clone()))
    }

    /// `round($duration_seconds / 60)` when there is a duration.
    fn runtime(&self) -> Option<Value> {
        self.recording
            .duration_seconds
            .filter(|seconds| *seconds != 0)
            .map(|seconds| Value::from((f64::from(seconds) / 60.0).round() as i64))
    }

    /// `appendImage()`: through the logo proxy when the setting asks for it.
    fn append_image(&self, xml: &mut String, tag: &str, value: Option<&Value>, attributes: &[(&str, &str)]) {
        let Some(Value::String(url)) = scalar_value(value).filter(|url| !empty(Some(url))) else {
            return;
        };
        let url = tmdb_image_url(url);
        let resolved = match self.environment {
            Some(environment) => environment.logo_proxy_url(&url),
            None => url,
        };
        *xml += &xml_element(tag, &Value::String(resolved), attributes, 1);
    }

    /// `uniqueid` (and `tmdbid` with `with_tmdbid`) for a TMDB id.
    fn append_tmdb_id(xml: &mut String, id: Option<&Value>, with_tmdbid: bool) -> bool {
        let id = scalar_value(id);
        if empty(id.as_ref()) {
            return false;
        }
        let id = id.unwrap_or_default();
        *xml += &xml_element("uniqueid", &id, &[("type", "tmdb"), ("default", "true")], 1);
        if with_tmdbid {
            *xml += &xml_element("tmdbid", &id, &[], 1);
        }
        true
    }

    /// `generateDvrMovieNfo()`
    fn movie(&self) -> String {
        let tmdb = meta(self.metadata(), "tmdb");
        let recording_title = self.title();
        let title = scalar_or(
            coalesce([key(&tmdb, "name"), key(&tmdb, "title"), Some(&recording_title)]),
            &self.recording.title,
        );
        let description = Self::optional(self.recording.description.as_ref());
        let plot = scalar_value(coalesce([key(&tmdb, "overview"), description.as_ref()]));
        let release_date = scalar_value(coalesce([key(&tmdb, "release_date"), key(&tmdb, "first_air_date")]));

        let mut xml = start("movie");
        for tag in ["title", "originaltitle", "sorttitle"] {
            xml += &xml_element(tag, &title, &[], 1);
        }
        if !empty(plot.as_ref()) {
            let plot = plot.unwrap_or_default();
            xml += &xml_element("plot", &plot, &[], 1);
            xml += &xml_element("outline", &outline(&json::to_string(&plot)), &[], 1);
        }
        if let Some(Value::String(date)) = release_date.filter(|date| !empty(Some(date))) {
            xml += &xml_element("year", &Value::String(substr4(&date)), &[], 1);
            xml += &xml_element("premiered", &Value::String(date), &[], 1);
        }
        append_scalar(&mut xml, "rating", key(&tmdb, "vote_average"));
        append_scalar(&mut xml, "votes", key(&tmdb, "vote_count"));
        match key(&tmdb, "runtime") {
            Some(runtime) if !empty(Some(runtime)) && is_scalar(runtime) => {
                xml += &xml_element("runtime", runtime, &[], 1);
            }
            _ => {
                if let Some(runtime) = self.runtime() {
                    xml += &xml_element("runtime", &runtime, &[], 1);
                }
            }
        }
        append_genres(&mut xml, key(&tmdb, "genres"));
        self.append_artwork(&mut xml, &tmdb);
        Self::append_tmdb_id(&mut xml, key(&tmdb, "id"), true);
        xml + "</movie>\n"
    }

    /// `generateDvrEpisodeNfo()`
    fn episode(&self) -> String {
        let metadata = self.metadata();
        let show = meta(metadata, "tmdb");
        let tmdb_episode = meta(metadata, "tmdb_episode");
        let tvmaze_episode = meta(metadata, "tvmaze_episode");
        let title = self.title();
        let subtitle = Self::optional(self.recording.subtitle.as_ref());
        let description = Self::optional(self.recording.description.as_ref());

        let episode_title = scalar_or(
            coalesce([
                key(&tmdb_episode, "name"),
                key(&tvmaze_episode, "name"),
                subtitle.as_ref(),
                Some(&title),
            ]),
            &self.recording.title,
        );
        let show_title = scalar_or(coalesce([key(&show, "name"), Some(&title)]), &self.recording.title);
        let plot = scalar_value(coalesce([
            key(&tmdb_episode, "overview"),
            key(&tvmaze_episode, "summary"),
            description.as_ref(),
        ]));
        let air_date = scalar_value(coalesce([
            key(&tmdb_episode, "air_date"),
            key(&tvmaze_episode, "airdate"),
        ]));

        let mut xml = start("episodedetails");
        xml += &xml_element("title", &episode_title, &[], 1);
        xml += &xml_element("showtitle", &show_title, &[], 1);
        append_scalar(&mut xml, "season", self.recording.season.map(Value::from).as_ref());
        append_scalar(&mut xml, "episode", self.recording.episode.map(Value::from).as_ref());
        if !empty(plot.as_ref()) {
            let plot = strings::strip_tags(&json::to_string(&plot.unwrap_or_default()));
            xml += &xml_element("plot", &Value::String(plot), &[], 1);
        }
        if let Some(Value::String(date)) = air_date.filter(|date| !empty(Some(date))) {
            xml += &xml_element("aired", &Value::String(date), &[], 1);
        }
        append_scalar(&mut xml, "rating", key(&tmdb_episode, "vote_average"));
        if let Some(runtime) = self.runtime() {
            xml += &xml_element("runtime", &runtime, &[], 1);
        }
        self.append_image(
            &mut xml,
            "thumb",
            coalesce([key(&tmdb_episode, "still_path"), key(&tmdb_episode, "still_url")]),
            &[],
        );
        if !Self::append_tmdb_id(&mut xml, key(&tmdb_episode, "id"), false) {
            Self::append_tmdb_id(&mut xml, key(&show, "id"), false);
        }
        xml + "</episodedetails>\n"
    }

    /// `generateDvrShowNfo()`
    fn show(&self) -> String {
        let metadata = self.metadata();
        let tmdb = meta(metadata, "tmdb");
        let tvmaze = meta(metadata, "tvmaze");
        let title = self.title();

        let show_title = scalar_or(
            coalesce([key(&tmdb, "name"), key(&tvmaze, "name"), Some(&title)]),
            &self.recording.title,
        );
        let plot = scalar_value(coalesce([key(&tmdb, "overview"), key(&tvmaze, "summary")]));
        let premiered = scalar_value(coalesce([key(&tmdb, "first_air_date"), key(&tvmaze, "premiered")]));

        let mut xml = start("tvshow");
        for tag in ["title", "originaltitle", "sorttitle"] {
            xml += &xml_element(tag, &show_title, &[], 1);
        }
        if !empty(plot.as_ref()) {
            let plot = strings::strip_tags(&json::to_string(&plot.unwrap_or_default()));
            xml += &xml_element("plot", &Value::String(plot.clone()), &[], 1);
            xml += &xml_element("outline", &outline(&plot), &[], 1);
        }
        if let Some(Value::String(date)) = premiered.filter(|date| !empty(Some(date))) {
            xml += &xml_element("year", &Value::String(substr4(&date)), &[], 1);
            xml += &xml_element("premiered", &Value::String(date), &[], 1);
        }
        append_scalar(&mut xml, "rating", key(&tmdb, "vote_average"));
        append_genres(&mut xml, key(&tmdb, "genres"));
        self.append_artwork(&mut xml, &tmdb);
        Self::append_tmdb_id(&mut xml, key(&tmdb, "id"), true);
        xml + "</tvshow>\n"
    }

    /// The poster, fanart and clear logo of a movie or show.
    fn append_artwork(&self, xml: &mut String, tmdb: &Value) {
        self.append_image(
            xml,
            "thumb",
            coalesce([key(tmdb, "poster_url"), key(tmdb, "poster_path")]),
            &[("aspect", "poster")],
        );
        self.append_image(
            xml,
            "fanart",
            coalesce([key(tmdb, "backdrop_url"), key(tmdb, "backdrop_path")]),
            &[],
        );
        self.append_image(
            xml,
            "thumb",
            coalesce([key(tmdb, "logo_url"), key(tmdb, "clearlogo")]),
            &[("aspect", "clearlogo")],
        );
    }
}

/// `startXml()`
fn start(root: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<{root}>\n")
}

/// `appendGenres()`: an array, a comma-separated string or a list of `{name}`.
fn append_genres(xml: &mut String, genres: Option<&Value>) {
    if empty(genres) {
        return;
    }
    let Some(genres) = genres.and_then(list_items) else {
        return;
    };
    for genre in genres {
        let name = item_name(&genre);
        if !empty(Some(&name)) {
            *xml += &xml_element("genre", &name, &[], 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfo_paths_follow_php() {
        assert_eq!(
            nfo_path("library/2025/Show/Show - S01E01.mp4"),
            "library/2025/Show/Show - S01E01.nfo"
        );
        assert_eq!(nfo_path("library/Movie"), "library/Movie");
        assert_eq!(
            show_path("library/2025/Show/Show - S01E01.mp4"),
            "library/2025/Show/tvshow.nfo"
        );
        assert_eq!(show_path("Show.ts"), "./tvshow.nfo");
        assert_eq!(show_path("/Show.ts"), "/tvshow.nfo");
    }
}
