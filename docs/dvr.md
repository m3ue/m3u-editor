# DVR internals

How recording rules become recordings, how the scheduler avoids recording an airing twice, and how a finished recording is filed in the library. The user-facing side (settings, rules, storage) is on the docs site's DVR page.

| Concern | Code (`app/src/`) |
| --- | --- |
| Rule matching | `dvr/scheduler.rs` (`Scheduler`) |
| Start, stop and resume | `dvr/tick.rs`, `dvr/recorder.rs` |
| Post-processing | `dvr/post_process.rs`, `dvr/comskip.rs` |
| Metadata enrichment | `dvr/enrich.rs` |
| Filing in the library | `dvr/library.rs`, `dvr/artwork.rs`, `dvr/nfo.rs` |
| TV or movie | `dvr/recording.rs` (`Recording::is_tv_content`) |
| Retention | `dvr/retention.rs` |
| Jobs | `jobs/dvr_schedule.rs` (tick, deep scan, start), `jobs/dvr_stop.rs`, `jobs/dvr_post_process.rs`, `jobs/dvr_library.rs` (enrich, integrate), `jobs/dvr_nfo.rs`, `jobs/dvr_comskip.rs`, `jobs/dvr_retention.rs` |
| UI actions | `dvr/actions.rs` (rule create and delete, recording deletes) |

Every DVR job runs on the DVR queue (`config::dvr_queue_name()`), whose Horizon supervisor `app:horizon` starts once it gets a job.

## Matching and the tick

Matching (rules against the guide) and the tick (starting and stopping recordings) are separate:

- **Deep scan** (`DvrDeepScan`): queued by `GenerateEpgCache` after every successful EPG cache build, for the playlists, custom playlists and merged playlists that use that EPG. It matches their enabled rules, highest `priority` first, over `DVR_INITIAL_LOOKAHEAD_DAYS` (14) and creates `scheduled` rows. Its lock is per owner set, so scans for different playlists don't block each other.
- **Immediate matching**: creating a rule, or switching one back on, calls `Scheduler::schedule_rule_immediately` in the same request, so the rule's recordings exist before the next EPG sync.
- **Tick** (`app:dvr-scheduler-tick`, every minute while DVR is on, and queued when rules change): fails `scheduled` rows whose window already ended, starts due ones (highest rule priority first, counting this tick's starts against each setting's `max_concurrent_recordings` and each guest's limit), stops `recording` rows past `scheduled_end`, and restarts recordings the proxy lost (it restarted mid-recording). It never reads the guide.

## Rule types

| Type | Matches | Afterward |
| --- | --- | --- |
| `series` | Upcoming programmes in the rule's scope whose title matches by `match_mode`: `contains` (the default), `exact`, `starts_with` (all case-insensitive), or `tmdb` (the programme's `tmdb_id`) | Stays enabled |
| `once` | One `programme_id`, or with none, the current dummy EPG slot on the rule's channel | Disabled once scheduled; disabled with a warning if an EPG refresh deleted its programme |
| `manual` | The rule's `manual_start` to `manual_end` on its channel | Stays enabled until the window passes |

A series rule's scope is its EPG channel, else its pinned channel's EPG channel, else every mapped channel of the DVR setting's playlist, so a rule never matches another playlist's guide. Once and manual rules skip the lookahead, since the user picked the time.

Padding (`start_early_seconds`, `end_late_seconds`, else the setting's defaults) widens `scheduled_start` and `scheduled_end`. `programme_start` and `programme_end` keep the guide's times, which dedup and post-processing use.

## Not recording an airing twice

**Series mode** decides whether a series rule skips airings it already has:

- `all`: every matching airing.
- `new_flag`: only programmes with XMLTV's `<new />` (`epg_programmes.is_new`).
- `unique_se`: skips an episode already scheduled, recording, completed or purged under the same series key.

When the mode isn't `all`, a programme with a season and episode is checked by `(series_key, season, episode)`. One without them (sports, news) is checked by date, within the rule's `sports_dedup_days` (else the setting's, else 2 days).

**The airing check** in `schedule_programme` runs for every rule type before a row is inserted. An airing is the same when its `programme_uid` matches (an MD5 of the EPG channel, title, season and episode, without the start time, so a schedule shift is still the same airing). Older rows without a uid match on `programme_start` and EPG channel instead. Within that airing:

- an active row (`scheduled`, `recording`, `post_processing`) or a `user_cancelled` one blocks scheduling;
- a `failed` row with attempts left (`attempt_count` under `DVR_MAX_ATTEMPTS_PER_AIRING`, 3) whose window hasn't ended is set back to `scheduled` and started if it's already airing;
- a `failed` row out of attempts blocks it.

`series_key` is `setting:{id}|title:{normalized title}`, so two rules in one setting for the same show share recordings. A row without a series key falls back to its rule.

**Keep Last** (`keep_last`) is retention, not dedup: the hourly retention job deletes a series key's completed recordings beyond the newest N, then applies `retention_days` and the disk quota.

## Status

```
scheduled -> recording -> post_processing -> completed
                                          \-> failed
cancelled (from any state before completed)
```

Only the active statuses hold an airing. `failed` is retried up to the attempt limit; `completed` doesn't stop a later airing of the same programme from recording under `all`.

## Stream URL

`Scheduler::stream_url` picks the rule's channel, else the owner's channel mapped to the programme's EPG channel (enabled first), and uses its proxy URL when both the DVR setting and the playlist proxy. The URL and channel are saved on the row when it's scheduled, so later edits don't change a recording in progress.

## Post-processing

`StopDvrRecording` stops the proxy's capture and queues `DvrPostProcess`, which (`post_process::run`):

1. downloads the HLS capture from the proxy;
2. joins the segments with FFmpeg into the setting's format, at a reserved output path;
3. runs comskip when the rule or setting asks (an `.edl` sidecar);
4. saves the file path, size and duration;
5. queues `EnrichDvrMetadata` when the setting has metadata enrichment on, else the NFO files (if on) and `IntegrateDvrRecordingToVod`;
6. deletes the local capture and marks the recording `completed`.

Enrichment (`dvr/enrich.rs`) finds the show on TMDB (with an API key) or TVmaze, then fills in a missing season and episode from the programme's `episode_num`, from an "S01 E06 Title" description prefix, or from the one TMDB episode that aired that day, then fetches the episode itself. Lookups are cached for 24 hours; confirmed misses (an empty result, a TVmaze 404) for one hour; errors aren't cached. It then queues the NFO files and the library integration.

## Filing in the library

`Recording::is_tv_content` decides series or movie, first answer wins:

1. the TMDB match's type (`tv` or `movie`);
2. a season or episode;
3. a parseable `episode_num`, or a Gracenote style programme id (`EP`, `SH`, `SP` are TV, `MV` a movie);
4. a category containing "movie" or "film": movie;
5. a series rule: TV;
6. no category: movie;
7. a category containing series, episode, tv, show, news, documentary or talk: TV;
8. a bare film genre: movie;
9. otherwise TV only with a subtitle.

`dvr/library.rs` then files it in the DVR setting's playlist, with no provider ids, so it never collides with imported content:

- **Series**: the "DVR Recordings" category, the series found by TMDB id, then TVmaze id, then name (and upgraded when richer metadata arrives later), the season (1 when unknown), and an episode tied to the recording. A missing episode number becomes the air date's MMDD (April 21 is 421), so a recording is never left out.
- **Movie**: a VOD channel in the "DVR Recordings" VOD group, tied to the recording.

Both are keyed by `dvr_recording_id`, so integrating again updates the row rather than adding one. Their stream URL is the recording's signed `/dvr/signed/{uuid}.{ext}` URL. Art no provider supplied is generated from the channel logo (`dvr/artwork.rs`) and marked as a stand-in that a later TMDB match replaces.

## Known gaps

- A once rule points at an `epg_programmes` id, which an EPG refresh replaces, so the rule disables itself even though the airing still exists.
- `scheduled_end` is fixed when the row is made, so a programme the guide later extends (a sports overrun) stops at the original end plus padding.
