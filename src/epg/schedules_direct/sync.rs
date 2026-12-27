//! `SchedulesDirectService::syncEpgData()`: the selected lineups merged, their schedules and
//! programs downloaded where their MD5 changed, and the guide written beside the current one,
//! which it replaces only once complete.

use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::Path;

use laravel::db::Values;
use laravel::http::client::{self, Error as HttpError};
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};

use super::cache::{CacheStore, ProgramRow, ScheduleRow};
use super::client::{
    Client, LINEUP_ALREADY_IN_ACCOUNT_CODE, LINEUP_NOT_IN_ACCOUNT_CODE, MAX_LINEUPS_CODE, TOO_MANY_LINEUP_CHANGES_CODE,
    code, decoded, is_int,
};
use super::{CACHE_FILE, Reason, SdError, artwork};
use crate::models::{Epg, EpgChannel};
use crate::support::json::{int, to_string, truthy};
use crate::support::xml::escape_html;
use crate::support::{app_time, storage};

/// SchedulesDirect allows 5000 stationIDs per `/schedules` request; 500 keeps a response well
/// inside its 10-minute cutoff.
const STATIONS_PER_CHUNK: usize = 500;
const CHUNK_DELAY_MILLISECONDS: u64 = 50;
/// Each `/schedules` batch is split into this many sub-groups (a count, not a size, so the
/// `/programs` requests and progress updates don't multiply with the days imported).
const PROGRESS_STEPS_PER_BATCH: usize = 10;
const MAX_RETRIES: usize = 2;
/// SchedulesDirect allows 5000 programIDs per `/programs` request.
const PROGRAMS_BATCH_SIZE: usize = 5000;
const PROGRAM_CACHE_QUERY_SIZE: usize = 1000;
/// The top-level `/programs` fields the guide reads; cast, crew and keywords are most of a
/// program's size.
const CACHED_PROGRAM_FIELDS: [&str; 8] = [
    "programID",
    "md5",
    "titles",
    "episodeTitle150",
    "descriptions",
    "genres",
    "metadata",
    "contentRating",
];
/// Artwork isn't covered by a program's MD5, so it's fetched again after this many days.
const ARTWORK_REFRESH_DAYS: i64 = 7;
/// Programs without artwork are checked again sooner, since art for new shows often arrives
/// after they're first listed.
const MISSING_ARTWORK_RETRY_HOURS: i64 = 24;

/// A station's airing of a program: its station ID and the schedule entry.
type Airing = (String, Value);

impl Client {
    /// `syncEpgData()`: a `TOKEN_EXPIRED` mid-sync logs in once and syncs again; a server
    /// error backs the account off.
    pub async fn sync(&mut self) -> Result<(), SdError> {
        tracing::debug!(
            epg_id = self.epg.id,
            chunk_size = STATIONS_PER_CHUNK,
            sd_debug = self.epg.sd_debug,
            "Starting SchedulesDirect sync"
        );
        let mut reauthenticated = false;
        loop {
            match self.perform_sync().await {
                Ok(()) => return self.clear_backoff().await,
                Err(SdError::Server(message)) => {
                    let retry_at = self.begin_backoff().await?;
                    return Err(self.rate_limited(retry_at, Some(message), Reason::ServerError));
                }
                Err(SdError::TokenExpired) if !reauthenticated => {
                    reauthenticated = true;
                    tracing::warn!(
                        epg_id = self.epg.id,
                        "SchedulesDirect token expired mid-sync (4006); re-authenticating once"
                    );
                    self.authenticate().await?;
                    self.refresh().await?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// `performEpgSync()`.
    async fn perform_sync(&mut self) -> Result<(), SdError> {
        match self.perform_sync_steps().await {
            Err(error @ (SdError::TokenExpired | SdError::RateLimited(_) | SdError::Reset)) => Err(error),
            Err(error) => {
                if self.was_reset().await? {
                    return Err(error);
                }
                let mut errors = match self.epg.sd_errors.clone() {
                    Some(Value::Array(errors)) => errors,
                    _ => Vec::new(),
                };
                errors.push(json!({ "timestamp": iso_string(), "message": error.to_string() }));
                self.update(Values::new().set("sd_errors", Value::Array(errors.clone())))
                    .await?;
                self.epg.sd_errors = Some(Value::Array(errors));
                tracing::error!(epg_id = self.epg.id, error = %error, "Failed to sync SchedulesDirect EPG data");
                Err(error)
            }
            Ok(()) => Ok(()),
        }
    }

    async fn perform_sync_steps(&mut self) -> Result<(), SdError> {
        if !self.has_valid_token() {
            self.authenticate().await?;
        }
        let lineup_ids = self.epg.lineup_ids();
        if lineup_ids.is_empty() {
            return Err(SdError::failed("No lineup configured for SchedulesDirect EPG"));
        }
        let fetch_artwork = self
            .epg
            .sd_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("enabled"))
            .is_some_and(truthy);

        self.stop_if_reset().await?;
        self.update(
            Values::new()
                .set("sd_errors", None::<Value>)
                .set("sd_last_sync", None::<laravel::time::civil::DateTime>)
                .set("sd_progress", 0),
        )
        .await?;
        self.epg.sd_errors = None;

        // Every selected lineup merged, a station carried by several kept once. A lineup that
        // can't be added to the account (slot or daily change limit) is recorded and skipped;
        // any other failure fails the sync, since an import missing a lineup would delete its
        // channels and their mappings.
        let path = storage::local_disk().join(format!("{}/{CACHE_FILE}", self.epg.folder_path()));
        let mut store = CacheStore::open(&path)?;
        store.begin_sync()?;
        let store = &mut store;

        let stamps = self.lineup_modified_stamps().await?;
        let mut map: Map<String, Value> = Map::new();
        let mut stations: Map<String, Value> = Map::new();
        let mut lineup_errors: Vec<Value> = Vec::new();
        for lineup_id in &lineup_ids {
            let lineup = match self.cached_lineup(store, lineup_id, stamps.get(lineup_id)).await {
                Ok(lineup) => lineup,
                Err(error) if [MAX_LINEUPS_CODE, TOO_MANY_LINEUP_CHANGES_CODE].contains(&error.code()) => {
                    lineup_errors.push(json!({
                        "timestamp": iso_string(),
                        "message": format!("Lineup {lineup_id}: {error}"),
                    }));
                    tracing::warn!(
                        epg_id = self.epg.id,
                        lineup_id,
                        error = %error,
                        "Skipping SchedulesDirect lineup that could not be added to the account"
                    );
                    continue;
                }
                Err(error) => return Err(error),
            };
            let (Some(Value::Array(lineup_map)), Some(Value::Array(lineup_stations))) =
                (lineup.get("map"), lineup.get("stations"))
            else {
                return Err(SdError::failed(format!(
                    "SchedulesDirect returned an invalid lineup for {lineup_id}"
                )));
            };
            for mapping in lineup_map {
                map.entry(station_key(mapping)).or_insert_with(|| mapping.clone());
            }
            for station in lineup_stations {
                stations.entry(station_key(station)).or_insert_with(|| station.clone());
            }
        }
        if lineup_errors.len() == lineup_ids.len() {
            let messages: Vec<String> = lineup_errors
                .iter()
                .map(|error| error.get("message").map(to_string).unwrap_or_default())
                .collect();
            return Err(SdError::failed(messages.join(" ")));
        }
        // An empty lineup would make the import delete every existing channel and its mappings
        if map.is_empty()
            && EpgChannel::query()
                .filter(EpgChannel::epg_id.eq(self.epg.id))
                .exists()
                .await?
        {
            return Err(SdError::failed(
                "SchedulesDirect returned no stations; keeping the existing EPG data",
            ));
        }
        let map: Vec<Value> = map.into_values().collect();
        let stations: Vec<Value> = stations.into_values().collect();

        // Station IDs refreshed from the current lineups on every sync, so stations
        // SchedulesDirect removed aren't requested (which gets the app blocked)
        // `array_column()` skips a mapping without one
        let station_values: Vec<Value> = map
            .iter()
            .filter_map(|mapping| mapping.get("stationID").filter(|id| !id.is_null()).cloned())
            .collect();
        self.stop_if_reset().await?;
        self.update(Values::new().set("sd_station_ids", Value::Array(station_values.clone())))
            .await?;
        let station_ids: Vec<String> = station_values.iter().map(to_string).collect();

        let today = app_time::instant().to_zoned_datetime(self.timezone.clone());
        let dates: Vec<String> = (0..self.epg.sd_days_to_import)
            .filter_map(|day| today.checked_add(day.days()).ok())
            .map(|day| day.strftime("%Y-%m-%d").to_string())
            .collect();

        self.write_guide(store, &map, &stations, &station_ids, &dates, fetch_artwork)
            .await?;

        let errors = (!lineup_errors.is_empty()).then(|| Value::Array(lineup_errors));
        self.update(
            Values::new()
                .set("sd_last_sync", self.column(app_time::instant()))
                .set("sd_errors", errors.clone())
                .set("sd_progress", 100),
        )
        .await?;
        self.epg.sd_errors = errors;
        tracing::debug!(
            epg_id = self.epg.id,
            stations_processed = station_ids.len(),
            "Successfully completed SchedulesDirect sync"
        );
        Ok(())
    }

    /// `getAccountLineupModifiedStamps()`: each account lineup's modified stamp from
    /// `/status`, or none when it can't be read, so every lineup downloads.
    async fn lineup_modified_stamps(&mut self) -> Result<HashMap<String, String>, SdError> {
        let status = match self.make_request("GET", "/status", &json!([])).await {
            Ok(status) => status,
            Err(SdError::TokenExpired) => return Err(SdError::TokenExpired),
            Err(error) => {
                tracing::warn!(epg_id = self.epg.id, error = %error, "SchedulesDirect /status request failed; downloading every lineup");
                return Ok(HashMap::new());
            }
        };
        let mut stamps = HashMap::new();
        for lineup in values(status.get("lineups")) {
            if let (Some(id), Some(modified)) = (
                lineup.get("lineup").filter(|value| !value.is_null()),
                lineup.get("modified").filter(|value| !value.is_null()),
            ) {
                stamps.insert(to_string(id), to_string(modified));
            }
        }
        Ok(stamps)
    }

    /// `getCachedLineup()`: from the cache while its modified stamp matches, else downloaded
    /// (and added to the account when needed) and cached.
    async fn cached_lineup(
        &mut self,
        store: &mut CacheStore,
        lineup_id: &str,
        modified: Option<&String>,
    ) -> Result<Value, SdError> {
        if let Some(modified) = modified
            && let Some(lineup) = store.lineup(lineup_id, modified)?
        {
            return Ok(lineup);
        }
        let lineup = self.get_or_add_lineup(lineup_id).await?;
        if let Some(modified) = modified
            && lineup.get("map").is_some_and(is_array)
            && lineup.get("stations").is_some_and(is_array)
        {
            store.put_lineup(lineup_id, modified, &lineup)?;
        }
        Ok(lineup)
    }

    /// `getOrAddLineup()`: the lineup's stations, adding it to the account first when it
    /// isn't subscribed yet.
    async fn get_or_add_lineup(&mut self, lineup_id: &str) -> Result<Value, SdError> {
        let endpoint = format!("/lineups/{lineup_id}");
        match self.make_request("GET", &endpoint, &json!([])).await {
            Ok(lineup) => Ok(lineup),
            Err(error)
                if error.code() == LINEUP_NOT_IN_ACCOUNT_CODE
                    || error.to_string().contains("not in account")
                    || error.to_string().contains("not subscribed") =>
            {
                tracing::debug!(
                    epg_id = self.epg.id,
                    "Adding lineup {lineup_id} to SchedulesDirect account"
                );
                self.add_lineup(&endpoint).await?;
                self.make_request("GET", &endpoint, &json!([])).await
            }
            Err(error) => Err(error),
        }
    }

    /// `addLineup()`: already-added is fine; the account limits get an actionable message.
    async fn add_lineup(&mut self, endpoint: &str) -> Result<(), SdError> {
        match self.make_request("PUT", endpoint, &json!([])).await {
            Ok(_) => Ok(()),
            Err(error) => match error.code() {
                LINEUP_ALREADY_IN_ACCOUNT_CODE => Ok(()),
                MAX_LINEUPS_CODE => Err(SdError::Failed {
                    message: "Your SchedulesDirect account has reached the maximum number of allowed lineups. Remove an existing lineup before adding a new one.".into(),
                    code: MAX_LINEUPS_CODE,
                }),
                TOO_MANY_LINEUP_CHANGES_CODE => Err(SdError::Failed {
                    message: "You have exceeded the daily limit of 6 lineup changes on your SchedulesDirect account. Please try again tomorrow.".into(),
                    code: TOO_MANY_LINEUP_CHANGES_CODE,
                }),
                _ => Err(error),
            },
        }
    }

    /// `streamProcessToXMLTV()`: written next to the guide file under a fixed name and moved
    /// over it once complete, so a failed sync keeps serving the last good guide.
    async fn write_guide(
        &mut self,
        store: &mut CacheStore,
        map: &[Value],
        stations: &[Value],
        station_ids: &[String],
        dates: &[String],
        fetch_artwork: bool,
    ) -> Result<(), SdError> {
        let disk = laravel::storage::disk("local")?;
        disk.make_directory(&self.epg.folder_path()).await?;
        let download = format!("{}.download", self.epg.file_path());
        disk.delete(&download).await?;
        let absolute = storage::local_disk().join(&download);
        let file = std::fs::File::create(&absolute)
            .map_err(|_| SdError::failed(format!("Cannot open file for writing: {}", absolute.display())))?;
        let mut writer = BufWriter::new(file);

        let written = self
            .write_guide_to(&mut writer, store, map, stations, station_ids, dates, fetch_artwork)
            .await;
        let flushed = writer.flush();
        drop(writer);
        let completed = match (written, flushed) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(error.into()),
        };
        let completed = self.stop_if_reset().await.and(completed);
        if let Err(error) = &completed
            && !matches!(error, SdError::TokenExpired | SdError::Reset)
        {
            tracing::error!(epg_id = self.epg.id, error = %error, "Failed to stream process to XMLTV");
        }
        if completed.is_err() {
            disk.delete(&download).await?;
        }
        if !matches!(completed, Err(SdError::Reset)) {
            self.update(Values::new().set("sd_progress", 100)).await?;
        }
        completed?;

        let guide = storage::local_disk().join(self.epg.file_path());
        std::fs::rename(&absolute, &guide)
            .map_err(|_| SdError::failed(format!("Cannot replace the EPG file: {}", guide.display())))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_guide_to(
        &mut self,
        file: &mut impl Write,
        store: &mut CacheStore,
        map: &[Value],
        stations: &[Value],
        station_ids: &[String],
        dates: &[String],
        fetch_artwork: bool,
    ) -> Result<(), SdError> {
        write_header(file, map, stations)?;
        self.write_programmes(file, store, station_ids, dates, fetch_artwork)
            .await?;
        file.write_all(b"</tv>\n")?;
        Ok(())
    }

    /// `runStreamSchedulesToXMLTV()`: each `/schedules` batch split into sub-groups, whose
    /// programs are refreshed in the cache and written with every airing.
    async fn write_programmes(
        &mut self,
        file: &mut impl Write,
        store: &mut CacheStore,
        station_ids: &[String],
        dates: &[String],
        fetch_artwork: bool,
    ) -> Result<(), SdError> {
        let total_steps = station_ids.len().div_ceil(STATIONS_PER_CHUNK) * PROGRESS_STEPS_PER_BATCH;
        let base_url = crate::playlist::output::m3u::Environment::new(
            crate::support::url::console_root(),
            crate::support::settings::GeneralSettings::load().await?,
        )
        .base_url;
        let uuid = self.epg.uuid.to_string();

        let mut step = 0;
        let mut total_written = 0;
        let mut total_program_ids = 0;
        // Programs requested this sync, so one carried in several sub-chunks is fetched once
        let mut requested: HashSet<String> = HashSet::new();
        for (index, chunk) in station_ids.chunks(STATIONS_PER_CHUNK).enumerate() {
            let schedules = self.schedule_chunk(store, chunk, dates, index + 1).await?;
            laravel::task::sleep(std::time::Duration::from_millis(CHUNK_DELAY_MILLISECONDS)).await;
            let Some(schedules) = schedules else {
                continue;
            };
            let size = schedules.len().div_ceil(PROGRESS_STEPS_PER_BATCH).max(1);
            for sub_chunk in schedules.chunks(size) {
                self.stop_if_reset().await?;
                step += 1;
                // The MD5 each schedule lists for its programs, and each program's airings
                let mut md5s: Vec<(String, String)> = Vec::new();
                let mut airings: Vec<(String, Vec<Airing>)> = Vec::new();
                let mut positions: HashMap<String, usize> = HashMap::new();
                for schedule in sub_chunk {
                    let Some(station_id) = schedule.get("stationID").filter(|id| truthy(id)).map(to_string) else {
                        continue;
                    };
                    for program in values(schedule.get("programs")) {
                        let Some(program_id) = program.get("programID").filter(|id| truthy(id)).map(to_string) else {
                            continue;
                        };
                        let md5 = program.get("md5").map(to_string).unwrap_or_default();
                        match positions.get(&program_id) {
                            Some(&position) => {
                                md5s[position].1 = md5;
                                airings[position].1.push((station_id.clone(), program.clone()));
                            }
                            None => {
                                positions.insert(program_id.clone(), md5s.len());
                                md5s.push((program_id.clone(), md5));
                                airings.push((program_id, vec![(station_id.clone(), program.clone())]));
                            }
                        }
                    }
                }
                total_program_ids += md5s.len();

                if !md5s.is_empty() {
                    let processed = self
                        .process_programs(
                            file,
                            store,
                            &md5s,
                            &airings,
                            &mut requested,
                            fetch_artwork,
                            &base_url,
                            &uuid,
                        )
                        .await;
                    match processed {
                        Ok(written) => {
                            total_written += written;
                            tracing::debug!(
                                step,
                                unique_program_ids = md5s.len(),
                                programs_written = written,
                                total_programs_written = total_written,
                                "Sub-chunk completed"
                            );
                        }
                        Err(error @ (SdError::TokenExpired | SdError::Server(_))) => return Err(error),
                        Err(error) => tracing::error!(step, error = %error, "Error processing sub-chunk programs"),
                    }
                }

                self.stop_if_reset().await?;
                let progress = (step as f64 / total_steps as f64 * 100.0) as i64;
                self.update(Values::new().set("sd_progress", progress.min(100))).await?;
            }
        }
        tracing::debug!(
            total_programs_written = total_written,
            programs_requested = requested.len(),
            steps_processed = step,
            "EPG processing completed"
        );

        // Schedules listed programmes but none could be fetched: replacing the guide would
        // leave every channel empty while the sync reports success
        if total_program_ids > 0 && total_written == 0 {
            return Err(SdError::failed(
                "SchedulesDirect returned no programmes; keeping the existing EPG data",
            ));
        }
        if let Some(first) = dates.first() {
            store.prune(first, station_ids, &self.epg.lineup_ids())?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_programs(
        &mut self,
        file: &mut impl Write,
        store: &mut CacheStore,
        md5s: &[(String, String)],
        airings: &[(String, Vec<Airing>)],
        requested: &mut HashSet<String>,
        fetch_artwork: bool,
        base_url: &str,
        uuid: &str,
    ) -> Result<usize, SdError> {
        self.refresh_program_cache(store, md5s, requested).await?;
        if fetch_artwork {
            let ids: Vec<String> = md5s.iter().map(|(id, _)| id.clone()).collect();
            self.refresh_program_artwork(store, &ids, base_url, uuid).await?;
        }
        write_cached_programs(file, store, airings, fetch_artwork, base_url, uuid)
    }

    /// `processScheduleChunks()` for one chunk of stations: retried once on a failure, and
    /// skipped when that fails too, unless the token expired or the server failed.
    async fn schedule_chunk(
        &mut self,
        store: &mut CacheStore,
        station_ids: &[String],
        dates: &[String],
        number: usize,
    ) -> Result<Option<Vec<Value>>, SdError> {
        for retry in 0..MAX_RETRIES {
            if retry > 0 {
                let seconds = 2_u64.pow(retry as u32).min(30);
                laravel::task::sleep(std::time::Duration::from_secs(seconds)).await;
            }
            match self.station_schedules(store, station_ids, dates).await {
                Ok(schedules) if !schedules.is_empty() => return Ok(Some(schedules)),
                Ok(_) => {}
                Err(SdError::TokenExpired) => return Err(SdError::TokenExpired),
                Err(error @ SdError::Server(_)) if retry == MAX_RETRIES - 1 => return Err(error),
                Err(_) => {}
            }
            if retry == MAX_RETRIES - 1 {
                tracing::error!("Max retries exceeded for chunk {number}, skipping");
            }
        }
        Ok(None)
    }

    /// `getStationSchedules()`: one entry per station-day, downloading only the station-days
    /// whose MD5 differs from the cached copy.
    async fn station_schedules(
        &mut self,
        store: &mut CacheStore,
        station_ids: &[String],
        dates: &[String],
    ) -> Result<Vec<Value>, SdError> {
        let cached = store.schedule_md5s(station_ids, dates)?;
        let current = self.schedule_md5s(station_ids, dates).await?;

        let mut changed_requests = Vec::new();
        let mut unchanged: Vec<(String, Vec<String>)> = Vec::new();
        for station_id in station_ids {
            let mut changed = Vec::new();
            for date in dates {
                let current_md5 = match &current {
                    // No data for this station-day yet; requesting it would return nothing
                    Some(current) => match current.get(station_id).and_then(|dates| dates.get(date)) {
                        Some(md5) => Some(md5),
                        None => continue,
                    },
                    // The md5 request failed: download the station-day
                    None => None,
                };
                let cached_md5 = cached.get(station_id).and_then(|dates| dates.get(date));
                if current_md5.is_some() && cached_md5 == current_md5 {
                    match unchanged.iter_mut().find(|(station, _)| station == station_id) {
                        Some((_, unchanged_dates)) => unchanged_dates.push(date.clone()),
                        None => unchanged.push((station_id.clone(), vec![date.clone()])),
                    }
                } else {
                    changed.push(date.clone());
                }
            }
            if !changed.is_empty() {
                changed_requests.push(json!({ "stationID": station_id, "date": changed }));
            }
        }
        tracing::debug!(
            epg_id = self.epg.id,
            stations = station_ids.len(),
            stations_with_changes = changed_requests.len(),
            unchanged_station_days = unchanged.iter().map(|(_, dates)| dates.len()).sum::<usize>(),
            "SchedulesDirect schedule MD5 comparison"
        );

        let mut schedules = Vec::new();
        if !changed_requests.is_empty() {
            let response = self
                .make_request("POST", "/schedules", &Value::Array(changed_requests))
                .await?;
            schedules = values(Some(&response)).cloned().collect();
            cache_schedules(store, &schedules)?;
        }
        if !unchanged.is_empty() {
            schedules.extend(store.schedules(&unchanged)?);
        }
        Ok(schedules)
    }

    /// `getScheduleMd5s()`: the current MD5 of every station-day with data, or none when the
    /// request fails for a reason other than the token or the server.
    async fn schedule_md5s(
        &mut self,
        station_ids: &[String],
        dates: &[String],
    ) -> Result<Option<HashMap<String, HashMap<String, String>>>, SdError> {
        let requests: Vec<Value> = station_ids
            .iter()
            .map(|station_id| json!({ "stationID": station_id, "date": dates }))
            .collect();
        let response = match self
            .make_request("POST", "/schedules/md5", &Value::Array(requests))
            .await
        {
            Ok(response) => response,
            Err(error @ (SdError::TokenExpired | SdError::Server(_))) => return Err(error),
            Err(error) => {
                tracing::warn!(error = %error, "SchedulesDirect /schedules/md5 request failed; downloading every station-day in this chunk");
                return Ok(None);
            }
        };
        let mut md5s: HashMap<String, HashMap<String, String>> = HashMap::new();
        for station_id in station_ids {
            for date in dates {
                let entry = response.get(station_id).and_then(|dates| dates.get(date));
                // A non-zero code (7100 schedule queued) means there's no data to fetch
                if let Some(entry) = entry.filter(|entry| is_array(entry))
                    && entry.get("code").map_or(0, int) == 0
                    && entry.get("md5").is_some_and(truthy)
                {
                    md5s.entry(station_id.clone())
                        .or_default()
                        .insert(date.clone(), entry.get("md5").map(to_string).unwrap_or_default());
                }
            }
        }
        Ok(Some(md5s))
    }

    /// `refreshProgramCache()`: the programs whose cached copy is missing or whose MD5
    /// differs from the schedule's, downloaded into the cache.
    async fn refresh_program_cache(
        &mut self,
        store: &mut CacheStore,
        md5s: &[(String, String)],
        requested: &mut HashSet<String>,
    ) -> Result<(), SdError> {
        let ids: Vec<String> = md5s.iter().map(|(id, _)| id.clone()).collect();
        let cached = store.program_md5s(&ids)?;
        let mut stale = Vec::new();
        for (program_id, md5) in md5s {
            if cached.get(program_id) != Some(md5) && !requested.contains(program_id) {
                stale.push(program_id.clone());
                requested.insert(program_id.clone());
            }
        }
        tracing::debug!(
            epg_id = self.epg.id,
            programs = md5s.len(),
            programs_to_download = stale.len(),
            "SchedulesDirect program MD5 comparison"
        );
        for (index, batch) in stale.chunks(PROGRAMS_BATCH_SIZE).enumerate() {
            if index > 0 {
                laravel::task::sleep(std::time::Duration::from_millis(100)).await;
            }
            self.cache_program_batch(store, batch, index).await?;
        }
        Ok(())
    }

    /// `cacheProgramBatch()`: `/programs` streamed to a temporary file and each program
    /// cached under the response's MD5, which SchedulesDirect says is authoritative.
    async fn cache_program_batch(
        &mut self,
        store: &mut CacheStore,
        batch: &[String],
        index: usize,
    ) -> Result<(), SdError> {
        let token = self.token();
        let temporary = std::env::temp_dir().join(format!("epg_programs_response_{}", laravel::str::uuid7()));
        let cached = self
            .cache_program_batch_through(store, batch, index, token, &temporary)
            .await;
        let _ = std::fs::remove_file(&temporary);
        match cached {
            Ok(()) => Ok(()),
            Err(error @ (SdError::TokenExpired | SdError::Server(_))) => Err(error),
            Err(error) => {
                tracing::error!(batch = index + 1, error = %error, "Error processing program batch");
                Ok(())
            }
        }
    }

    async fn cache_program_batch_through(
        &mut self,
        store: &mut CacheStore,
        batch: &[String],
        index: usize,
        token: Option<String>,
        temporary: &Path,
    ) -> Result<(), SdError> {
        let mut status = self
            .post_to_file("/programs", batch, token.as_deref(), 300, temporary)
            .await?;
        let mut error = error_body(status, temporary);
        if error.get("code").and_then(Value::as_i64) == Some(2055) && is_int(error.get("code")) {
            self.handle_debug_not_enabled().await?;
            tracing::debug!("Retrying program batch request without debug header");
            status = self
                .post_to_file("/programs", batch, token.as_deref(), 300, temporary)
                .await?;
            error = error_body(status, temporary);
        }
        if error.get("code").and_then(Value::as_i64) == Some(4006) && is_int(error.get("code")) {
            return Err(self.token_expired(token.as_deref(), &error, "/programs").await);
        }
        if status >= 500 {
            return Err(SdError::Server(format!(
                "SchedulesDirect /programs request failed with HTTP {status}"
            )));
        }
        if !(200..300).contains(&status) {
            tracing::error!(batch = index + 1, status, "Failed to fetch program batch");
            return Ok(());
        }

        let mut rows = Vec::new();
        let mut cached = 0;
        let reader = std::io::BufReader::new(std::fs::File::open(temporary)?);
        for_each_item(reader, |program| {
            let program_id = program.get("programID").filter(|id| truthy(id));
            // Entries with a code (6001 program queued) carry no program data
            let (Some(program_id), 0) = (program_id, program.get("code").map_or(0, int)) else {
                return Ok(());
            };
            let data: Map<String, Value> = program
                .as_object()
                .map(|fields| {
                    fields
                        .iter()
                        .filter(|(key, _)| CACHED_PROGRAM_FIELDS.contains(&key.as_str()))
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect()
                })
                .unwrap_or_default();
            rows.push(ProgramRow {
                program_id: to_string(program_id),
                md5: program.get("md5").map(to_string).unwrap_or_default(),
                data: Value::Object(data),
            });
            if rows.len() >= 500 {
                store.put_programs(&rows)?;
                cached += rows.len();
                rows.clear();
            }
            Ok(())
        })?;
        store.put_programs(&rows)?;
        cached += rows.len();
        tracing::debug!(
            batch = index + 1,
            programs_requested = batch.len(),
            programs_cached = cached,
            "Program batch cached"
        );
        Ok(())
    }

    /// A JSON POST whose response body is streamed to `path` (`->sink()`): the status.
    async fn post_to_file(
        &self,
        endpoint: &str,
        data: &[String],
        token: Option<&str>,
        timeout: i64,
        path: &Path,
    ) -> Result<u16, SdError> {
        let mut request = client::post(Self::url(endpoint)).json(data).timeout(timeout.seconds());
        for (name, value) in self.headers(token) {
            request = request.header(name, value);
        }
        let failed = |error: HttpError| SdError::Server(format!("SchedulesDirect {endpoint} request failed: {error}"));
        let response = request.stream().await.map_err(failed)?;
        let status = response.status().as_u16();
        let mut chunks = response.chunks();
        let mut file = std::fs::File::create(path)?;
        use laravel::stream::TryStreamExt;
        while let Some(chunk) = chunks.try_next().await.map_err(failed)? {
            file.write_all(&chunk)?;
        }
        Ok(status)
    }

    /// `refreshProgramArtwork()`: artwork for the cached programs that have none yet, or
    /// whose artwork is older than `ARTWORK_REFRESH_DAYS`.
    async fn refresh_program_artwork(
        &mut self,
        store: &mut CacheStore,
        program_ids: &[String],
        base_url: &str,
        uuid: &str,
    ) -> Result<(), SdError> {
        let now = app_time::instant().as_second();
        let needing = store.programs_needing_artwork(
            program_ids,
            now - ARTWORK_REFRESH_DAYS * 86_400,
            now - MISSING_ARTWORK_RETRY_HOURS * 3600,
        )?;
        for batch in needing.chunks(PROGRAMS_BATCH_SIZE) {
            let (mut artwork, failed) = self.program_artwork(batch, base_url, uuid).await?;
            // Failed requests stay unstamped so the next sync tries them again
            let fetched: Vec<String> = batch.iter().filter(|id| !failed.contains(*id)).cloned().collect();
            if !fetched.is_empty() {
                // The image URI only: the URL is rebuilt from it when the guide is written
                for images in artwork.values_mut() {
                    if let Value::Array(images) = images {
                        for image in images {
                            if let Value::Object(image) = image {
                                image.shift_remove("url");
                            }
                        }
                    }
                }
                store.put_artwork(&fetched, &artwork, app_time::instant().as_second())?;
            }
        }
        Ok(())
    }

    /// `getProgramArtwork()`: artwork keyed by the requested programID, falling back to the
    /// series artwork on the 10 character root ID, and the programs whose request failed.
    async fn program_artwork(
        &mut self,
        program_ids: &[String],
        base_url: &str,
        uuid: &str,
    ) -> Result<(HashMap<String, Value>, Vec<String>), SdError> {
        if program_ids.is_empty() {
            return Ok((HashMap::new(), Vec::new()));
        }
        tracing::debug!(
            program_count = program_ids.len(),
            "Fetching program artwork from SchedulesDirect"
        );
        let fetched = async {
            let (mut artwork, mut failed) = self.artwork_batches(program_ids, base_url, uuid).await?;
            let mut missing: Vec<(String, Vec<String>)> = Vec::new();
            for program_id in program_ids {
                if !artwork.contains_key(program_id) && program_id.len() > 10 {
                    let root = program_id.get(..10).unwrap_or(program_id).to_owned();
                    match missing.iter_mut().find(|(id, _)| *id == root) {
                        Some((_, programs)) => programs.push(program_id.clone()),
                        None => missing.push((root, vec![program_id.clone()])),
                    }
                }
            }
            if !missing.is_empty() {
                let roots: Vec<String> = missing.iter().map(|(root, _)| root.clone()).collect();
                let (root_artwork, failed_roots) = self.artwork_batches(&roots, base_url, uuid).await?;
                for (root, programs) in &missing {
                    if let Some(images) = root_artwork.get(root) {
                        for program_id in programs {
                            artwork.insert(program_id.clone(), images.clone());
                        }
                    }
                    if failed_roots.contains(root) {
                        failed.extend(programs.iter().cloned());
                    }
                }
                let mut seen = HashSet::new();
                failed.retain(|id| seen.insert(id.clone()));
            }
            tracing::debug!(
                programs_with_artwork = artwork.len(),
                total_programs = program_ids.len(),
                root_ids_requested = missing.len(),
                "Successfully fetched program artwork"
            );
            Ok::<_, SdError>((artwork, failed))
        }
        .await;
        match fetched {
            Ok(fetched) => Ok(fetched),
            Err(SdError::TokenExpired) => Err(SdError::TokenExpired),
            Err(error) => {
                tracing::error!(error = %error, program_count = program_ids.len(), "Exception while fetching program artwork");
                Ok((HashMap::new(), program_ids.to_vec()))
            }
        }
    }

    /// `fetchArtworkBatches()`: `/metadata/programs/` in batches of 500, the selected artwork
    /// keyed by the programID SchedulesDirect echoes, and the IDs of failed batches.
    async fn artwork_batches(
        &mut self,
        program_ids: &[String],
        base_url: &str,
        uuid: &str,
    ) -> Result<(HashMap<String, Value>, Vec<String>), SdError> {
        let mut artwork = HashMap::new();
        let mut failed = Vec::new();
        let batches: Vec<&[String]> = program_ids.chunks(500).collect();
        for (index, batch) in batches.iter().enumerate() {
            tracing::debug!(batch = index + 1, batch_size = batch.len(), "Processing artwork batch");
            let token = self.token();
            let mut response = self.post_artwork(batch, token.as_deref()).await?;
            let mut data = decoded(&response);
            if code(&data).and_then(Value::as_i64) == Some(2055) && is_int(code(&data)) {
                self.handle_debug_not_enabled().await?;
                tracing::debug!("Retrying artwork request without debug header");
                response = self.post_artwork(batch, token.as_deref()).await?;
                data = decoded(&response);
            }
            if code(&data).and_then(Value::as_i64) == Some(4006) && is_int(code(&data)) {
                return Err(self.token_expired(token.as_deref(), &data, "/metadata/programs/").await);
            }

            if response.successful() && is_array(&data) {
                for program in values(Some(&data)) {
                    let program_id = program.get("programID").filter(|id| truthy(id)).map(to_string);
                    if let (Some(program_id), Some(Value::Array(items))) = (program_id, program.get("data"))
                        && !items.is_empty()
                    {
                        let selected = artwork::select_best(items, base_url, uuid);
                        if !selected.is_empty() {
                            artwork.insert(program_id, Value::Array(selected));
                        }
                    }
                }
            } else {
                failed.extend(batch.iter().cloned());
                tracing::error!(
                    batch = index + 1,
                    status = response.status().as_u16(),
                    response = %response.text(),
                    "Failed to fetch program artwork batch"
                );
            }
            if index < batches.len() - 1 {
                laravel::task::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        Ok((artwork, failed))
    }

    async fn post_artwork(&self, batch: &[String], token: Option<&str>) -> Result<client::Response, SdError> {
        // The endpoint needs its trailing slash
        let mut request = client::post(Self::url("/metadata/programs/"))
            .json(batch)
            .timeout(30.seconds());
        for (name, value) in self.headers(token) {
            request = request.header(name, value);
        }
        request.await.map_err(|error| SdError::failed(error.to_string()))
    }

    /// `$epg->update()`: the columns and `updated_at`.
    async fn update(&self, values: Values) -> Result<(), SdError> {
        Epg::query()
            .filter(Epg::id.eq(self.epg.id))
            .update_values(values.set("updated_at", self.column(app_time::instant())))
            .await?;
        Ok(())
    }
}

/// `cacheSchedules()`: the station-days of a `/schedules` response; error entries carry no
/// metadata and are skipped.
fn cache_schedules(store: &mut CacheStore, schedules: &[Value]) -> Result<(), SdError> {
    let mut rows = Vec::new();
    for schedule in schedules {
        let station_id = schedule.get("stationID").filter(|value| truthy(value));
        let metadata = schedule.get("metadata");
        let date = metadata
            .and_then(|metadata| metadata.get("startDate"))
            .filter(|value| truthy(value));
        let md5 = metadata
            .and_then(|metadata| metadata.get("md5"))
            .filter(|value| truthy(value));
        if let (Some(station_id), Some(date), Some(md5), true) =
            (station_id, date, md5, schedule.get("programs").is_some_and(is_array))
        {
            rows.push(ScheduleRow {
                station_id: to_string(station_id),
                date: to_string(date),
                md5: to_string(md5),
                schedule: schedule.clone(),
            });
        }
    }
    store.put_schedules(&rows)?;
    Ok(())
}

/// `writeCachedPrograms()`: every airing of the programs, from the cache, marking them used.
fn write_cached_programs(
    file: &mut impl Write,
    store: &mut CacheStore,
    airings: &[(String, Vec<Airing>)],
    fetch_artwork: bool,
    base_url: &str,
    uuid: &str,
) -> Result<usize, SdError> {
    let by_program: HashMap<&str, &Vec<Airing>> = airings.iter().map(|(id, airings)| (id.as_str(), airings)).collect();
    let ids: Vec<String> = airings.iter().map(|(id, _)| id.clone()).collect();
    let mut written = 0;
    for chunk in ids.chunks(PROGRAM_CACHE_QUERY_SIZE) {
        for row in store.use_programs(chunk)? {
            let Ok(program @ Value::Object(_)) = serde_json::from_str::<Value>(&row.data) else {
                continue;
            };
            let mut images = None;
            if fetch_artwork && let Some(artwork) = row.artwork.as_deref().filter(|artwork| !artwork.is_empty()) {
                images = Some(current_image_urls(
                    serde_json::from_str(artwork).unwrap_or(Value::Null),
                    base_url,
                    uuid,
                ));
            }
            for (station_id, schedule) in by_program.get(row.program_id.as_str()).copied().into_iter().flatten() {
                // `$artworkCache['programs'][$programData->programID]`
                let artwork = images
                    .as_ref()
                    .filter(|_| program.get("programID").map(to_string).as_deref() == Some(&row.program_id));
                write_programme(file, station_id, schedule, &program, artwork)?;
                written += 1;
            }
        }
    }
    Ok(written)
}

/// `withCurrentImageUrls()`: cached artwork's URLs rebuilt from each image's URI, so a new
/// proxy base URL applies without fetching it again.
fn current_image_urls(artwork: Value, base_url: &str, uuid: &str) -> Value {
    let Value::Array(images) = artwork else {
        return Value::Array(Vec::new());
    };
    Value::Array(
        images
            .into_iter()
            .map(|mut image| {
                if let Some(uri) = image.get("uri").filter(|uri| !uri.is_null()).map(to_string) {
                    let last_update = image.get("last_update").filter(|stamp| !stamp.is_null()).map(int);
                    if let Value::Object(fields) = &mut image {
                        fields.insert(
                            "url".into(),
                            json!(artwork::image_url(&uri, base_url, uuid, last_update)),
                        );
                    }
                }
                image
            })
            .collect(),
    )
}

/// `writeXMLTVHeader()`: the channels, with each station's first logo.
fn write_header(file: &mut impl Write, map: &[Value], stations: &[Value]) -> std::io::Result<()> {
    file.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n")?;
    file.write_all(b"<tv generator-info-name=\"m3u editor SchedulesDirect Integration\" generator-info-url=\"https://github.com/sparkison/m3u-editor\">\n")?;

    // `extractStationArtworkFromLineup()`
    let mut logos: HashMap<String, String> = HashMap::new();
    let mut by_id: HashMap<String, &Value> = HashMap::new();
    for station in stations {
        let station_id = station.get("stationID").map(to_string).unwrap_or_default();
        if truthy(station.get("stationID").unwrap_or(&Value::Null))
            && let Some(logo) =
                values(station.get("stationLogo")).find_map(|logo| logo.get("URL").filter(|url| truthy(url)))
        {
            logos.insert(station_id.clone(), to_string(logo));
        }
        by_id.insert(station_id, station);
    }

    for mapping in map {
        let station_id = mapping.get("stationID").map(to_string).unwrap_or_default();
        let Some(station) = by_id.get(&station_id) else {
            continue;
        };
        writeln!(file, "  <channel id=\"{station_id}\">")?;
        if let Some(name) = station.get("name").filter(|name| truthy(name)) {
            writeln!(
                file,
                "    <display-name>{}</display-name>",
                escape_html(&to_string(name))
            )?;
        }
        if let Some(callsign) = station.get("callsign").filter(|callsign| truthy(callsign)) {
            writeln!(
                file,
                "    <display-name>{}</display-name>",
                escape_html(&to_string(callsign))
            )?;
        }
        let number = mapping
            .get("channel")
            .filter(|channel| !channel.is_null())
            .or_else(|| station.get("callsign"))
            .map(to_string)
            .unwrap_or_default();
        writeln!(file, "    <display-name>{}</display-name>", escape_html(&number))?;
        if let Some(logo) = logos.get(&station_id) {
            writeln!(file, "    <icon src=\"{}\" />", escape_html(logo))?;
        }
        writeln!(file, "  </channel>")?;
    }
    Ok(())
}

/// `writeProgramToXMLTV()`.
fn write_programme(
    file: &mut impl Write,
    station_id: &str,
    schedule: &Value,
    program: &Value,
    artwork: Option<&Value>,
) -> std::io::Result<()> {
    let air = schedule.get("airDateTime").map(to_string).unwrap_or_default();
    let duration = schedule.get("duration").map_or(0, int);
    let start = parse_air_time(&air);
    let stop = start.clone() + duration.seconds();
    writeln!(
        file,
        "  <programme channel=\"{station_id}\" start=\"{}\" stop=\"{}\">",
        start.strftime("%Y%m%d%H%M%S +0000"),
        stop.strftime("%Y%m%d%H%M%S +0000")
    )?;

    let title = program.pointer("/titles/0/title120");
    if let Some(title) = title.filter(|title| truthy(title)) {
        writeln!(file, "    <title>{}</title>", escape_html(&to_string(title)))?;
    }
    if let Some(subtitle) = program.get("episodeTitle150").filter(|subtitle| truthy(subtitle)) {
        writeln!(file, "    <sub-title>{}</sub-title>", escape_html(&to_string(subtitle)))?;
    }
    let description = program.pointer("/descriptions/description1000/0/description");
    if let Some(description) = description.filter(|description| truthy(description)) {
        writeln!(file, "    <desc>{}</desc>", escape_html(&to_string(description)))?;
    }

    for image in values(artwork) {
        let text = |key: &str| escape_html(&image.get(key).map(to_string).unwrap_or_default());
        writeln!(
            file,
            "    <icon src=\"{}\" type=\"{}\" width=\"{}\" height=\"{}\" orient=\"{}\" size=\"{}\" />",
            text("url"),
            text("type"),
            image.get("width").map_or(0, int),
            image.get("height").map_or(0, int),
            text("orient"),
            text("size")
        )?;
    }

    if program.get("genres").is_some_and(truthy) {
        for genre in values(program.get("genres")) {
            writeln!(file, "    <category>{}</category>", escape_html(&to_string(genre)))?;
        }
    }

    if program.get("metadata").is_some_and(truthy) {
        for metadata in values(program.get("metadata")) {
            let gracenote = metadata.get("Gracenote");
            let season = gracenote
                .and_then(|gracenote| gracenote.get("season"))
                .filter(|value| !value.is_null());
            let episode = gracenote
                .and_then(|gracenote| gracenote.get("episode"))
                .filter(|value| !value.is_null());
            if let (Some(season), Some(episode)) = (season, episode) {
                let season = (int(season) - 1).max(0);
                let episode = (int(episode) - 1).max(0);
                writeln!(
                    file,
                    "    <episode-num system=\"xmltv_ns\">{season}.{episode}.</episode-num>"
                )?;
                break;
            }
        }
    }

    if program.get("contentRating").is_some_and(truthy) {
        for rating in values(program.get("contentRating")) {
            if rating.get("country").and_then(Value::as_str) == Some("USA") {
                writeln!(
                    file,
                    "    <rating system=\"{}\"><value>{}</value></rating>",
                    escape_html(&rating.get("body").map(to_string).unwrap_or_default()),
                    escape_html(&rating.get("code").map(to_string).unwrap_or_default())
                )?;
                break;
            }
        }
    }

    if schedule.get("new").is_some_and(truthy) {
        writeln!(file, "    <new />")?;
    }
    writeln!(file, "  </programme>")
}

/// `Carbon::parse($airDateTime)`, in UTC: SchedulesDirect sends `2026-12-10T00:00:00Z`.
fn parse_air_time(value: &str) -> laravel::time::ZonedDateTime {
    let utc = laravel::time::tz::TimeZone::UTC;
    value
        .parse::<Timestamp>()
        .ok()
        .or_else(|| {
            value
                .parse::<laravel::time::civil::DateTime>()
                .ok()
                .and_then(|at| at.to_zoned_datetime(utc.clone()).ok())
                .map(|at| at.timestamp())
        })
        .unwrap_or_else(app_time::instant)
        .to_zoned_datetime(utc)
}

/// The items of a decoded JSON list or object (`foreach`), none for anything else.
fn values(value: Option<&Value>) -> Box<dyn Iterator<Item = &Value> + '_> {
    match value {
        Some(Value::Array(items)) => Box::new(items.iter()),
        Some(Value::Object(fields)) => Box::new(fields.values()),
        _ => Box::new(std::iter::empty()),
    }
}

fn is_array(value: &Value) -> bool {
    matches!(value, Value::Array(_) | Value::Object(_))
}

/// A station's key in the merged lineup (`$map[$mapping['stationID']] ??=`).
fn station_key(entry: &Value) -> String {
    entry.get("stationID").map(to_string).unwrap_or_default()
}

/// `now()->toISOString()`: UTC with milliseconds.
fn iso_string() -> String {
    app_time::instant()
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%S%.6fZ")
        .to_string()
}

/// `sinkedErrorBody()`: the decoded body of a failed request streamed to `path`.
fn error_body(status: u16, path: &Path) -> Value {
    if (200..300).contains(&status) {
        return Value::Object(Map::new());
    }
    std::fs::read(path)
        .ok()
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .filter(|body| body.is_object())
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// `Items::fromFile()`: each item of a top-level JSON list (or object), streamed.
fn for_each_item(reader: impl std::io::Read, each: impl FnMut(Value) -> Result<(), SdError>) -> Result<(), SdError> {
    use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

    struct Items<F>(F, Option<SdError>);

    impl<'de, F: FnMut(Value) -> Result<(), SdError>> Visitor<'de> for &mut Items<F> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON list or object")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
            while let Some(item) = items.next_element::<Value>()? {
                if self.1.is_none()
                    && let Err(error) = (self.0)(item)
                {
                    self.1 = Some(error);
                }
            }
            Ok(())
        }

        fn visit_map<A: MapAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
            while let Some((_, item)) = items.next_entry::<String, Value>()? {
                if self.1.is_none()
                    && let Err(error) = (self.0)(item)
                {
                    self.1 = Some(error);
                }
            }
            Ok(())
        }
    }

    impl<'de, F: FnMut(Value) -> Result<(), SdError>> DeserializeSeed<'de> for &mut Items<F> {
        type Value = ();

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
            deserializer.deserialize_any(self)
        }
    }

    let mut items = Items(each, None);
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    (&mut items)
        .deserialize(&mut deserializer)
        .map_err(|error| SdError::failed(error.to_string()))?;
    items.1.map_or(Ok(()), Err)
}
