//! Demo data for screenshots, local development only: `dvr:seed-demo`, completed DVR
//! recordings made from programmes that really aired, and `watch:seed-demo`, viewing sessions
//! and viewer progress over real titles. Each tags what it makes so `--purge` removes it.

use std::collections::HashSet;
use std::path::PathBuf;

use laravel::OrAbort;
use laravel::console::{Console, command};
use laravel::db::{self, Json, Selection, Values, col};
use laravel::time::{Timestamp, ToSpan};
use serde_json::json;

use crate::dvr::recording::{Recording, Setting};
use crate::dvr::{enrich, library, post_process};
use crate::models::{DvrSetting, PlaylistAuth};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// The commercial block written to every other recording's EDL, in seconds, when the clip is
/// long enough to hold it, so comskip skipping can be shown.
const EDL_COMMERCIAL: (u32, u32) = (30, 60);

/// Refuses to run where `APP_ENV` is production (the container's default) unless forced.
fn guard(command: &str, force: bool) -> laravel::Result<()> {
    let environment = crate::config::editor().app_env.unwrap_or_else(|| "production".into());
    if environment == "production" && !force {
        return Err(laravel::Error::msg(format!(
            "{command} makes demo data for screenshots and refuses to run in production. Pass --force to run it anyway."
        )));
    }
    Ok(())
}

/// A programme that aired on one of the playlist's channels, with that channel.
#[derive(db::FromRow, Clone)]
struct Aired {
    epg_id: i64,
    epg_channel_id: String,
    title: String,
    subtitle: Option<String>,
    description: Option<String>,
    category: Option<String>,
    start_time: Timestamp,
    end_time: Option<Timestamp>,
    episode_num: Option<String>,
    season: Option<i16>,
    episode: Option<i16>,
    is_new: bool,
    icon: Option<String>,
    rating: Option<String>,
    source_channel_id: i64,
}

impl Aired {
    fn is_episode(&self) -> bool {
        self.season.is_some() && self.episode.is_some()
    }
}

/// Seed completed demo DVR recordings from programmes that aired in the last three days, each
/// with a generated test clip, then filed in the VOD/Series library like a real recording.
#[command("dvr:seed-demo")]
pub async fn seed_dvr(
    /// DVR setting ID to seed (defaults to the first enabled setting owned by a playlist).
    #[arg(long)]
    setting: Option<i64>,
    /// Number of recordings to create.
    #[arg(long, default_value_t = 10)]
    count: usize,
    /// Playlist auth ID or username to own the recordings, or "none" (defaults to the one the
    /// setting's existing recordings use). M3U TV lists only a guest's own recordings.
    #[arg(long)]
    playlist_auth: Option<String>,
    /// Length of each generated test clip, in seconds.
    #[arg(long, default_value_t = 120)]
    duration: u32,
    /// Skip adding the recordings to the VOD/Series library.
    #[arg(long)]
    no_integrate: bool,
    /// Remove every previously seeded demo recording and exit.
    #[arg(long)]
    purge: bool,
    /// Run even where APP_ENV is production.
    #[arg(long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    guard("dvr:seed-demo", force)?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    if purge {
        return purge_recordings(&settings, console).await;
    }

    let dvr_setting = match setting {
        Some(id) => DvrSetting::query().find(id).await?,
        None => {
            DvrSetting::query()
                .filter(DvrSetting::enabled.eq(true) & DvrSetting::playlist_id.is_not_null())
                .order_by(DvrSetting::id)
                .first()
                .await?
        }
    };
    let Some(dvr_setting) = dvr_setting else {
        return Err(laravel::Error::msg(
            "No enabled DVR setting owned by a playlist was found. Pass --setting=<id>.",
        ));
    };
    let Some(playlist_id) = dvr_setting.playlist_id else {
        return Err(laravel::Error::msg(format!(
            "DVR setting {} doesn't belong to a playlist.",
            dvr_setting.id
        )));
    };
    let Some(setting) = Setting::query().find(dvr_setting.id).await? else {
        return Err(laravel::Error::msg("The DVR setting disappeared."));
    };
    let playlist_auth_id = resolve_playlist_auth(dvr_setting.id, playlist_auth.as_deref()).await?;
    let count = count.max(1);
    let duration = duration.max(10);

    let programmes = pick_programmes(playlist_id, count, &timezone).await?;
    if programmes.is_empty() {
        return Err(laravel::Error::msg(format!(
            "No past EPG programmes found on the enabled, EPG-mapped live channels of playlist {playlist_id}."
        )));
    }

    let disk = setting.disk();
    let format = setting.output_format().to_lowercase();
    console.info(format!("Generating a {duration}s test clip with ffmpeg..."));
    let clip = generate_clip(&format, duration).await?;
    console.info(format!(
        "Seeding {} demo recording(s) for DVR setting {} (playlist {playlist_id}, playlist auth {})...",
        programmes.len(),
        dvr_setting.id,
        playlist_auth_id.map_or("none".to_owned(), |id| id.to_string()),
    ));

    let result = async {
        let mut integration = library::Integration::new(&settings, &timezone);
        for (index, programme) in programmes.iter().enumerate() {
            let id = create_recording(&dvr_setting, programme, playlist_auth_id, duration, &timezone).await?;
            let Some(recording) = Recording::query().find(id).await? else {
                continue;
            };
            let path = post_process::reserve_output_path(&recording, &setting, &disk, &timezone)
                .await
                .map_err(laravel::Error::msg)?;
            let target = crate::dvr::comskip::full_path(&disk, &path);
            tokio::fs::copy(&clip, &target).await?;
            let size = tokio::fs::metadata(&target).await.map_or(0, |metadata| metadata.len());
            db::table("dvr_recordings")
                .filter(col("id").eq(id))
                .update(
                    Values::new()
                        .set("file_path", path.clone())
                        .set("file_size_bytes", i64::try_from(size).unwrap_or(i64::MAX)),
                )
                .await?;

            let with_edl = index % 2 == 0 && duration > EDL_COMMERCIAL.1;
            if with_edl {
                tokio::fs::write(
                    target.with_extension("edl"),
                    format!("{:.2}\t{:.2}\t0\n", EDL_COMMERCIAL.0, EDL_COMMERCIAL.1),
                )
                .await?;
            }

            if !no_integrate {
                // The steps a finished recording goes through (EnrichDvrMetadata, then
                // IntegrateDvrRecordingToVod), run inline, so the library item starts with a
                // TMDB/TVMaze match's artwork like a real recording
                let integrated = async {
                    let recording = Recording::query().find(id).await?.or_abort(404)?;
                    enrich::enrich(&recording, Some(&setting), &timezone).await?;
                    let recording = Recording::query().find(id).await?.or_abort(404)?;
                    integration.integrate(&recording, Some(&setting)).await?;
                    recording.set_step(None, &timezone).await
                }
                .await;
                if let Err(error) = integrated {
                    console.warn(format!("  Library integration failed for [{id}]: {error}"));
                }
            }

            let label = match (programme.season, programme.episode) {
                (Some(season), Some(episode)) => format!("{} S{season:02}E{episode:02}", programme.title),
                _ => programme.title.clone(),
            };
            console.line(format!("  [{id}] {label}{}", if with_edl { " (with EDL)" } else { "" }));
        }
        Ok::<_, laravel::Error>(())
    }
    .await;
    let _ = tokio::fs::remove_file(&clip).await;
    result?;

    console.info("Done. Refresh content in M3U TV to see them. Remove them with: m3ue-worker dvr:seed-demo --purge");
    Ok(())
}

/// Every seeded recording deleted through the DVR's delete, which removes its file and the
/// library items made from it.
async fn purge_recordings(settings: &GeneralSettings, console: &mut Console) -> laravel::Result<()> {
    let ids: Vec<i64> = db::table("dvr_recordings")
        .filter(db::raw!("(metadata->>'demo_seed')::boolean IS TRUE"))
        .pluck("id")
        .await?;
    let clock = crate::dvr::actions::Clock {
        now: app_time::instant(),
        timezone: settings.timezone(),
        settings,
    };
    for id in &ids {
        if let Some(target) = crate::dvr::actions::Target::find(*id).await? {
            crate::dvr::actions::delete(&clock, &target).await?;
        }
    }
    console.info(format!("Removed {} demo recording(s).", ids.len()));
    Ok(())
}

/// The guest who owns the recordings: the one named, none, or (unnamed) the one the setting's
/// recordings use most.
async fn resolve_playlist_auth(setting_id: i64, option: Option<&str>) -> laravel::Result<Option<i64>> {
    match option {
        Some("none") => Ok(None),
        Some(option) => {
            let auth = match option.parse::<i64>() {
                Ok(id) => PlaylistAuth::query().find(id).await?,
                Err(_) => {
                    PlaylistAuth::query()
                        .filter(PlaylistAuth::username.eq(option))
                        .first()
                        .await?
                }
            };
            auth.map(|auth| Some(auth.id))
                .ok_or_else(|| laravel::Error::msg(format!("Playlist auth '{option}' not found.")))
        }
        None => {
            let used: Vec<i64> = db::table("dvr_recordings")
                .filter(col("dvr_setting_id").eq(setting_id) & col("playlist_auth_id").is_not_null())
                .pluck("playlist_auth_id")
                .await?;
            let mut counts = std::collections::HashMap::<i64, usize>::new();
            for id in used {
                *counts.entry(id).or_default() += 1;
            }
            Ok(counts.into_iter().max_by_key(|(_, uses)| *uses).map(|(id, _)| id))
        }
    }
}

/// A varied set of programmes that aired in the last three days, each at least 15 minutes:
/// up to three episodes of one series (to show season grouping), then single series episodes
/// and one-off programmes in turn, each with a title of its own.
async fn pick_programmes(
    playlist_id: i64,
    count: usize,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<Vec<Aired>> {
    // The guide's times are the app timezone's wall clock
    let now = app_time::now(timezone);
    let since = now.checked_sub(72.hours()).unwrap_or(now);
    let candidates: Vec<Aired> = db::table("epg_programmes")
        .select([
            col("epg_programmes.epg_id").into(),
            col("epg_programmes.epg_channel_id").into(),
            col("epg_programmes.title").into(),
            col("epg_programmes.subtitle").into(),
            col("epg_programmes.description").into(),
            col("epg_programmes.category").into(),
            col("epg_programmes.start_time").into(),
            col("epg_programmes.end_time").into(),
            col("epg_programmes.episode_num").into(),
            col("epg_programmes.season").into(),
            col("epg_programmes.episode").into(),
            col("epg_programmes.is_new").into(),
            col("epg_programmes.icon").into(),
            col("epg_programmes.rating").into(),
            col("channels.id").alias("source_channel_id"),
        ] as [Selection; 15])
        .join(
            "epg_channels",
            col("epg_channels.epg_id").eq(col("epg_programmes.epg_id"))
                & col("epg_channels.channel_id").eq(col("epg_programmes.epg_channel_id")),
        )
        .join("channels", col("channels.epg_channel_id").eq(col("epg_channels.id")))
        .filter(
            col("channels.playlist_id").eq(playlist_id)
                & col("channels.enabled").eq(true)
                & col("channels.is_vod").eq(false)
                & col("epg_programmes.end_time").lt(now)
                & col("epg_programmes.start_time").gt(since),
        )
        .order_by(db::raw!("random()"))
        .limit(500)
        .get()
        .await?;
    let candidates: Vec<Aired> = candidates
        .into_iter()
        .filter(|programme| {
            !programme.title.trim().is_empty()
                && programme
                    .end_time
                    .is_some_and(|end| end.as_second() - programme.start_time.as_second() >= 15 * 60)
        })
        .collect();

    let mut picked: Vec<Aired> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();

    // One series with at least two distinct episodes, up to three of them in order
    if count >= 3 {
        let mut by_title: Vec<(String, Vec<Aired>)> = Vec::new();
        for programme in candidates.iter().filter(|programme| programme.is_episode()) {
            match by_title.iter_mut().find(|(title, _)| *title == programme.title) {
                Some((_, airings)) => {
                    if !airings
                        .iter()
                        .any(|aired| (aired.season, aired.episode) == (programme.season, programme.episode))
                    {
                        airings.push(programme.clone());
                    }
                }
                None => by_title.push((programme.title.clone(), vec![programme.clone()])),
            }
        }
        if let Some((title, mut airings)) = by_title.into_iter().find(|(_, airings)| airings.len() >= 2) {
            airings.sort_by_key(|aired| (aired.season, aired.episode));
            picked.extend(airings.into_iter().take(3));
            used.insert(title);
        }
    }

    let pools: [Vec<&Aired>; 2] = [
        candidates.iter().filter(|programme| programme.is_episode()).collect(),
        candidates.iter().filter(|programme| !programme.is_episode()).collect(),
    ];
    let mut cursors = [0, 0];
    let mut pool = 0;
    while picked.len() < count && (cursors[0] < pools[0].len() || cursors[1] < pools[1].len()) {
        if cursors[pool] >= pools[pool].len() {
            pool = 1 - pool;
        }
        let programme = pools[pool][cursors[pool]];
        cursors[pool] += 1;
        if used.insert(programme.title.clone()) {
            picked.push(programme.clone());
            pool = 1 - pool;
        }
    }
    picked.truncate(count);
    Ok(picked)
}

/// A completed recording of the programme, tagged `demo_seed` for `--purge`.
async fn create_recording(
    setting: &DvrSetting,
    programme: &Aired,
    playlist_auth_id: Option<i64>,
    duration: u32,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<i64> {
    let start = app_time::from_wall_clock(programme.start_time, timezone);
    let end = app_time::from_wall_clock(programme.end_time.unwrap_or(programme.start_time), timezone);
    let early = i64::from(setting.default_start_early_seconds);
    let late = i64::from(setting.default_end_late_seconds);
    let shifted = |at: Timestamp, seconds: i64| Timestamp::from_second(at.as_second() + seconds).unwrap_or(at);
    let normalized = crate::xtream::normalize_series_title(&programme.title);
    let wall = app_time::column(app_time::instant(), timezone);
    db::table("dvr_recordings")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", setting.user_id)
                .set("dvr_setting_id", setting.id)
                .set("playlist_auth_id", playlist_auth_id)
                .set("channel_id", programme.source_channel_id)
                .set("status", "completed")
                .set("title", programme.title.clone())
                .set(
                    "series_key",
                    crate::dvr::scheduler::series_key(setting.id, &programme.title),
                )
                .set("normalized_title", (!normalized.is_empty()).then_some(normalized))
                .set("subtitle", programme.subtitle.clone())
                .set("description", programme.description.clone())
                .set("season", programme.season)
                .set("episode", programme.episode)
                .set("scheduled_start", app_time::to_second(shifted(start, -early)))
                .set("scheduled_end", app_time::to_second(shifted(end, late)))
                .set("actual_start", app_time::to_second(start))
                .set("actual_end", app_time::to_second(end))
                .set("programme_start", app_time::to_second(start))
                .set("programme_end", app_time::to_second(end))
                .set("duration_seconds", i64::from(duration))
                .set("attempt_count", 1)
                .set("metadata", Json(json!({"demo_seed": true})))
                .set(
                    "epg_programme_data",
                    Json(json!({
                        "epg_id": programme.epg_id,
                        "epg_channel_id": programme.epg_channel_id,
                        "episode_num": programme.episode_num,
                        "category": programme.category,
                        "icon": programme.icon,
                        "rating": programme.rating,
                        "is_new": programme.is_new,
                    })),
                )
                .set("created_at", wall)
                .set("updated_at", wall),
            "id",
        )
        .await
}

/// One test-pattern clip (a moving pattern, a running timer and a tone) that every seeded
/// recording gets a copy of.
async fn generate_clip(format: &str, duration: u32) -> laravel::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("m3ue-dvr-demo-{}.{format}", laravel::str::uuid()));
    let mut command = tokio::process::Command::new(crate::config::editor().dvr_ffmpeg_path());
    command
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
        .args(["-t", &duration.to_string()])
        .args(["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"])
        .args(["-c:a", "aac", "-b:a", "128k"]);
    if format == "mp4" {
        command.args(["-movflags", "+faststart"]);
    }
    command.arg(&path).kill_on_drop(true);
    let output = laravel::task::timeout(std::time::Duration::from_secs(600), command.output())
        .await
        .map_err(|_| laravel::Error::msg("ffmpeg took over 10 minutes to generate the test clip."))??;
    if !output.status.success() || !path.is_file() {
        let message = String::from_utf8_lossy(if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        return Err(laravel::Error::msg(format!(
            "ffmpeg failed to generate the test clip: {}",
            message.trim()
        )));
    }
    Ok(path)
}

/// Where `watch:seed-demo` lists the progress rows it made, which have no column to tag.
fn seeded_progress_file() -> PathBuf {
    crate::support::storage::local_disk().join("demo-seed/watch-progress.json")
}

/// A small seeded generator (SplitMix64): varied demo data without a dependency.
struct Dice(u64);

impl Dice {
    fn new() -> Self {
        let seed = app_time::instant().as_nanosecond().unsigned_abs() as u64;
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `low..=high`.
    fn range(&mut self, low: i64, high: i64) -> i64 {
        if high <= low {
            return low;
        }
        low + (self.next() % (high - low + 1) as u64) as i64
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[(self.next() % items.len() as u64) as usize])
    }
}

/// A title a session or progress row can be about, with the playlist it's on.
#[derive(db::FromRow, Clone)]
struct Title {
    id: i64,
    playlist_id: i64,
}

/// An episode, with its series and place in it.
#[derive(db::FromRow, Clone)]
struct EpisodeTitle {
    id: i64,
    playlist_id: i64,
    series_id: i64,
    season: Option<i32>,
    episode_num: Option<i32>,
}

/// Seed viewing activity over the user's real channels, movies and episodes: finished
/// sessions spread over the last `--days` (the dashboard's watch charts and Watch History),
/// and part-watched progress for the playlists' viewers (Continue Watching).
#[command("watch:seed-demo")]
pub async fn seed_watch(
    /// User ID or email whose playlists to draw from (defaults to the first admin).
    #[arg(long)]
    user: Option<String>,
    /// How many days back the sessions spread over.
    #[arg(long, default_value_t = 30)]
    days: i64,
    /// How many viewing sessions to create.
    #[arg(long, default_value_t = 80)]
    sessions: usize,
    /// Progress rows to create for each viewer (0 for none).
    #[arg(long, default_value_t = 6)]
    progress: usize,
    /// Only this viewer's progress (an ID); defaults to the admin viewer of each of the user's
    /// playlists.
    #[arg(long)]
    viewer: Option<i64>,
    /// Remove every previously seeded session and progress row and exit.
    #[arg(long)]
    purge: bool,
    /// Run even where APP_ENV is production.
    #[arg(long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    guard("watch:seed-demo", force)?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    if purge {
        return purge_watch(console).await;
    }

    let owner = match user.as_deref() {
        Some(user) => match user.parse::<i64>() {
            Ok(id) => crate::models::User::query().find(id).await?,
            Err(_) => {
                crate::models::User::query()
                    .filter(crate::models::User::email.eq(user))
                    .first()
                    .await?
            }
        },
        None => {
            crate::models::User::query()
                .filter(crate::models::User::is_admin.eq(true))
                .order_by(crate::models::User::id)
                .first()
                .await?
        }
    };
    let Some(owner) = owner else {
        return Err(laravel::Error::msg("No such user (pass --user=<id or email>)."));
    };

    let mut dice = Dice::new();
    let live = titles(owner.id, false, 40).await?;
    let movies = titles(owner.id, true, 40).await?;
    let series = series_runs(owner.id, 8).await?;
    if live.is_empty() && movies.is_empty() && series.is_empty() {
        return Err(laravel::Error::msg(format!(
            "User {} has no enabled channels, movies or episodes to watch.",
            owner.id
        )));
    }

    let created = seed_sessions(
        &mut dice,
        &owner,
        &live,
        &movies,
        &series,
        sessions,
        days.max(1),
        &settings,
    )
    .await?;
    console.info(format!(
        "Created {created} viewing session(s) over the last {} day(s).",
        days.max(1)
    ));

    if progress > 0 {
        let viewers = match viewer {
            Some(id) => {
                crate::models::PlaylistViewer::query()
                    .filter(crate::models::PlaylistViewer::id.eq(id))
                    .get()
                    .await?
            }
            None => {
                let playlists: Vec<i64> = db::table("playlists")
                    .filter(col("user_id").eq(owner.id))
                    .pluck("id")
                    .await?;
                crate::models::PlaylistViewer::query()
                    .filter(
                        col("viewerable_type").is_in(["playlist", "App\\Models\\Playlist"])
                            & col("viewerable_id").is_in(playlists)
                            & col("is_admin").eq(true),
                    )
                    .get()
                    .await?
            }
        };
        let mut made = Vec::new();
        for viewer in &viewers {
            let ids = seed_progress(&mut dice, viewer, &movies, &series, progress, &timezone).await?;
            console.line(format!(
                "  Viewer {} ({}): {} progress row(s)",
                viewer.id,
                viewer.name,
                ids.len()
            ));
            made.extend(ids);
        }
        remember_progress(&made).await?;
        if viewers.is_empty() {
            console
                .warn("No admin viewers found on the user's playlists; no progress was seeded (pass --viewer=<id>).");
        }
    }
    console.info("Done. Remove it all with: m3ue-worker watch:seed-demo --purge");
    Ok(())
}

/// Up to `limit` of the user's enabled live channels (EPG-mapped first) or movies, shuffled.
async fn titles(user_id: i64, vod: bool, limit: u64) -> laravel::Result<Vec<Title>> {
    db::table("channels")
        .select(["id", "playlist_id"])
        .filter(
            col("user_id").eq(user_id)
                & col("enabled").eq(true)
                & col("is_vod").eq(vod)
                & col("is_aio_failover_clone").eq(false)
                & col("playlist_id").is_not_null(),
        )
        .order_by(db::raw!("(epg_channel_id IS NULL), random()"))
        .limit(limit)
        .get()
        .await
}

/// A few of the user's series, each with its first dozen episodes in order.
async fn series_runs(user_id: i64, limit: u64) -> laravel::Result<Vec<Vec<EpisodeTitle>>> {
    let series: Vec<i64> = db::table("series")
        .filter(
            col("user_id").eq(user_id)
                & col("enabled").eq(true)
                & db::exists(
                    db::table("episodes")
                        .select(["id"])
                        .filter(col("episodes.series_id").eq(col("series.id")) & col("episodes.enabled").eq(true)),
                ),
        )
        .order_by(db::raw!("random()"))
        .limit(limit)
        .pluck("id")
        .await?;
    let mut runs = Vec::new();
    for series_id in series {
        let episodes: Vec<EpisodeTitle> = db::table("episodes")
            .select(["id", "playlist_id", "series_id", "season", "episode_num"])
            .filter(col("series_id").eq(series_id) & col("enabled").eq(true) & col("is_aio_failover_clone").eq(false))
            .order_by(col("season").asc())
            .order_by(col("episode_num").asc())
            .limit(12)
            .get()
            .await?;
        if !episodes.is_empty() {
            runs.push(episodes);
        }
    }
    Ok(runs)
}

/// Finished sessions over the last `days`: mostly evenings, a few favorites watched again and
/// again (so the most-watched chart has a clear top), and a series watched in order.
#[allow(clippy::too_many_arguments)]
async fn seed_sessions(
    dice: &mut Dice,
    owner: &crate::models::User,
    live: &[Title],
    movies: &[Title],
    series: &[Vec<EpisodeTitle>],
    count: usize,
    days: i64,
    settings: &GeneralSettings,
) -> laravel::Result<usize> {
    const HOURS: [i64; 24] = [
        1, 1, 0, 0, 0, 0, 1, 2, 2, 2, 2, 2, 3, 3, 3, 3, 4, 6, 9, 12, 12, 10, 6, 3,
    ];
    const CLIENTS: [(&str, &str); 4] = [
        ("192.168.1.24", "M3U TV/1.4 (Android TV; SHIELD)"),
        ("192.168.1.31", "M3U TV/1.4 (tvOS; Apple TV 4K)"),
        ("192.168.1.57", "VLC/3.0.21 LibVLC/3.0.21"),
        (
            "192.168.1.62",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/131.0",
        ),
    ];
    let timezone = settings.timezone();
    let recorder = crate::proxy::history::Recorder::new(crate::playlist::short_urls::app_url(), settings.clone());
    let now = app_time::to_second(app_time::now(&timezone));
    let favorite_live = live.first();
    let favorite_movie = movies.first();
    let mut next_episode = 0usize;
    let mut created = 0;
    for _ in 0..count {
        // The kind and title: favorites take a good share
        let roll = dice.range(0, 99);
        let (metadata, playlist_id, minutes) = if roll < 45 && !live.is_empty() {
            let channel = if dice.chance(40) {
                favorite_live
            } else {
                dice.pick(live)
            };
            let Some(channel) = channel else { continue };
            (
                json!({"type": "channel", "channel_id": channel.id}),
                channel.playlist_id,
                dice.range(12, 110),
            )
        } else if roll < 75 && !movies.is_empty() {
            let movie = if dice.chance(25) {
                favorite_movie
            } else {
                dice.pick(movies)
            };
            let Some(movie) = movie else { continue };
            (
                json!({"type": "channel", "channel_id": movie.id}),
                movie.playlist_id,
                dice.range(35, 125),
            )
        } else if let Some(run) = series.first().filter(|_| dice.chance(60)).or_else(|| dice.pick(series)) {
            let episode = &run[next_episode % run.len()];
            next_episode += 1;
            (
                json!({"type": "episode", "episode_id": episode.id}),
                episode.playlist_id,
                dice.range(18, 46),
            )
        } else {
            continue;
        };
        let Some(content) = recorder.resolve_content(&metadata).await? else {
            continue;
        };

        // When: a day in the window, an hour weighted to the evening
        let total: i64 = HOURS.iter().sum();
        let mut slot = dice.range(0, total - 1);
        let hour = HOURS.iter().position(|weight| {
            slot -= weight;
            slot < 0
        });
        let back = dice.range(0, days - 1) * 86_400 + dice.range(0, 3_599);
        let start_of_day = now.as_second() - now.as_second().rem_euclid(86_400);
        let started = start_of_day - back + hour.unwrap_or(20) as i64 * 3_600;
        let duration = minutes * 60;
        if started + duration >= now.as_second() {
            continue;
        }
        let at = |second: i64| Timestamp::from_second(second).unwrap_or(now);
        let (ip, agent) = CLIENTS[(dice.next() % CLIENTS.len() as u64) as usize];
        let bitrate = if content.content_type == "live" {
            750_000
        } else {
            1_000_000
        };
        let id = db::table("stream_watch_sessions")
            .insert_get_id(
                Values::new()
                    .set("user_id", owner.id)
                    .set("playlist_type", "playlist")
                    .set("playlist_id", playlist_id)
                    .set("content_type", content.content_type)
                    .set("channel_id", content.channel_id)
                    .set("episode_id", content.episode_id)
                    .set("series_id", content.series_id)
                    .set("title", content.title)
                    .set("episode_title", content.episode_title)
                    .set("season_number", content.season_number)
                    .set("episode_number", content.episode_number)
                    .set("year", content.year)
                    .set("tmdb_id", content.tmdb_id)
                    .set("imdb_id", content.imdb_id)
                    .set("thumbnail_url", content.thumbnail_url)
                    .set("proxy_stream_id", format!("demo-{}", laravel::str::uuid()))
                    .set("proxy_client_id", format!("demo-{}", laravel::str::uuid()))
                    .set("username", owner.name.clone())
                    .set("ip_address", ip)
                    .set("user_agent", agent)
                    .set("is_transcoded", false)
                    .set("is_timeshift", false)
                    .set(
                        "media_info",
                        content.media_info.map(|info| Json(serde_json::Value::Object(info))),
                    )
                    .set("metadata", Json(json!({"demo_seed": true})))
                    .set("started_at", at(started))
                    .set("last_seen_at", at(started + duration))
                    .set("ended_at", at(started + duration))
                    .set("duration_seconds", duration)
                    .set("bytes_served", duration * bitrate)
                    .set("end_reason", "disconnected")
                    .set("created_at", at(started))
                    .set("updated_at", at(started + duration)),
                "id",
            )
            .await?;
        if content.content_type == "live" {
            // What was on, when the guide still holds that day
            let _ = crate::proxy::history::record_programme(id, &timezone).await;
        }
        created += 1;
    }
    Ok(created)
}

/// Part-watched progress for the viewer, through the Xtream API's own save: movies stopped part
/// way, one finished, and a series with its first episodes done and the next one started (so
/// Continue Watching offers it). Titles the viewer already has progress for are left alone.
async fn seed_progress(
    dice: &mut Dice,
    viewer: &crate::models::PlaylistViewer,
    movies: &[Title],
    series: &[Vec<EpisodeTitle>],
    count: usize,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<Vec<i64>> {
    let on_playlist = |playlist_id: i64| {
        matches!(viewer.viewerable_type.as_str(), "playlist" | "App\\Models\\Playlist")
            && viewer.viewerable_id == playlist_id
    };
    // Newest first: the in-progress titles lead, so a small `--progress` keeps them
    let mut entries: Vec<serde_json::Value> = Vec::new();
    if let Some(run) = series
        .iter()
        .find(|run| run.len() >= 3 && on_playlist(run[0].playlist_id))
    {
        for (index, episode) in run.iter().take(3).enumerate().rev() {
            let duration = 42 * 60;
            let position = if index < 2 { duration } else { dice.range(6, 30) * 60 };
            entries.push(json!({
                "content_type": "episode",
                "stream_id": episode.id,
                "series_id": episode.series_id,
                "season_number": episode.season,
                "episode_number": episode.episode_num,
                "position_seconds": position,
                "duration_seconds": duration,
            }));
        }
    }
    let mut finished = None;
    for (index, movie) in movies.iter().filter(|movie| on_playlist(movie.playlist_id)).enumerate() {
        let duration = dice.range(85, 130) * 60;
        let position = if index == 0 {
            duration
        } else {
            duration * dice.range(15, 80) / 100
        };
        let entry = json!({
            "content_type": "vod",
            "stream_id": movie.id,
            "position_seconds": position,
            "duration_seconds": duration,
        });
        if index == 0 {
            finished = Some(entry);
        } else {
            entries.push(entry);
        }
    }
    entries.truncate(count);
    if entries.len() < count {
        entries.extend(finished);
    }

    let now = app_time::to_second(app_time::now(timezone)).as_second();
    let mut made = Vec::new();
    // Saved oldest first, so the newest (index 0) is the last one saved
    for (index, entry) in entries.iter().enumerate().rev() {
        let exists = db::table("viewer_watch_progress")
            .filter(
                col("playlist_viewer_id").eq(viewer.id)
                    & col("content_type").eq(entry["content_type"].as_str().unwrap_or_default())
                    & col("stream_id").eq(entry["stream_id"].as_i64().unwrap_or_default()),
            )
            .exists()
            .await?;
        if exists {
            continue;
        }
        let back = index as i64 * 7 * 3_600 + dice.range(0, 3_000);
        let watched = Timestamp::from_second(now - back).unwrap_or_else(|_| app_time::now(timezone));
        let input = crate::http::input::Input::from_map(entry.as_object().cloned().unwrap_or_default());
        let saved = crate::xtream::viewers::save_progress(viewer, &input, watched, timezone).await?;
        if let Some(id) = saved.get("id").and_then(serde_json::Value::as_i64) {
            made.push(id);
        }
    }
    Ok(made)
}

/// Adds the progress rows made to those already listed for `--purge`.
async fn remember_progress(ids: &[i64]) -> laravel::Result<()> {
    let path = seeded_progress_file();
    let mut all: Vec<i64> = tokio::fs::read(&path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    all.extend_from_slice(ids);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, serde_json::to_vec(&all)?).await?;
    Ok(())
}

/// The seeded sessions (tagged in their metadata) and progress rows (listed in the file).
async fn purge_watch(console: &mut Console) -> laravel::Result<()> {
    let sessions = db::table("stream_watch_sessions")
        .filter(db::raw!("(metadata->>'demo_seed')::boolean IS TRUE"))
        .delete()
        .await?;
    let path = seeded_progress_file();
    let ids: Vec<i64> = tokio::fs::read(&path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut progress = 0;
    for chunk in ids.chunks(500) {
        progress += db::table("viewer_watch_progress")
            .filter(col("id").is_in(chunk.to_vec()))
            .delete()
            .await?;
    }
    let _ = tokio::fs::remove_file(&path).await;
    console.info(format!(
        "Removed {sessions} demo session(s) and {progress} demo progress row(s)."
    ));
    Ok(())
}
