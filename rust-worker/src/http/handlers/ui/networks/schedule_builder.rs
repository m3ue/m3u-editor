//! A network's Schedule Builder (`ManualScheduleBuilder`): the page, and the JSON routes its
//! day list and media pool call (each answering with the day's programmes and a toast), over
//! `crate::network::manual_schedule`.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use super::{NetworkRow, PATH, access, find};
use crate::models::User;
use crate::network::manual_schedule::{Added, Builder, Day, MediaPool, NowPlaying, Programme, Template, browser_zone};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/networks/{record}/schedule-builder", show);
    route.get("/networks/{record}/schedule-builder/day", day);
    route.get("/networks/{record}/schedule-builder/media", media);
    route.get("/networks/{record}/schedule-builder/now-playing", now_playing);
    route.post("/networks/{record}/schedule-builder/programmes", add);
    route.post("/networks/{record}/schedule-builder/reorder", reorder);
    route.put("/networks/{record}/schedule-builder/programmes/{programme}/pin", pin);
    route.delete("/networks/{record}/schedule-builder/programmes/{programme}", remove);
    route.post("/networks/{record}/schedule-builder/clear", clear);
    route.post("/networks/{record}/schedule-builder/copy", copy);
    route.post("/networks/{record}/schedule-builder/template", template);
}

#[derive(Page)]
#[page("networks/ScheduleBuilder")]
pub struct ScheduleBuilder {
    title: String,
    network: BuilderNetwork,
}

#[typescript]
#[derive(Serialize)]
pub struct BuilderNetwork {
    id: i64,
    name: String,
    schedule_type: String,
    schedule_window_days: i64,
    /// `per_day` or `weekly`.
    recurrence_mode: String,
    gap_seconds: i64,
    edit_url: String,
    /// The edit page's Schedule Settings tab, where the schedule type is picked.
    settings_url: String,
}

/// What a change answers: whether it was made, the day's programmes after it, and the toast.
#[derive(Serialize, Default)]
pub struct Outcome {
    success: bool,
    programmes: Option<Vec<Programme>>,
    toast: Option<BuilderToast>,
}

#[derive(Serialize)]
pub struct BuilderToast {
    /// `success`, `warning`, `info` or `danger`.
    r#type: String,
    message: String,
}

fn toast(kind: &str, message: String) -> Option<BuilderToast> {
    Some(BuilderToast {
        r#type: kind.to_owned(),
        message,
    })
}

async fn builder(user: &User, id: i64) -> laravel::Result<(NetworkRow, Builder)> {
    access(user)?;
    let network = find(user, id).await?;
    let media_playlist_id = match network.media_server_integration_id {
        Some(server) => db::table("media_server_integrations")
            .filter(col("id").eq(server))
            .value::<Option<i64>>("playlist_id")
            .await?
            .flatten(),
        None => None,
    };
    let builder = Builder {
        network_id: network.id,
        user_id: network.user_id,
        gap_seconds: i64::from(network.schedule_gap_seconds),
        schedule_window_days: i64::from(network.schedule_window_days),
        media_playlist_id,
        zone: GeneralSettings::load().await?.timezone(),
    };
    Ok((network, builder))
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let (network, _) = builder(&user, id).await?;
    Ok(ScheduleBuilder {
        title: lang::get("Schedule Builder"),
        network: BuilderNetwork {
            id: network.id,
            name: network.name,
            schedule_type: network.schedule_type,
            schedule_window_days: i64::from(network.schedule_window_days),
            recurrence_mode: network
                .manual_schedule_recurrence
                .unwrap_or_else(|| "per_day".to_owned()),
            gap_seconds: i64::from(network.schedule_gap_seconds),
            edit_url: format!("{PATH}/{id}/edit"),
            settings_url: format!("{PATH}/{id}/edit?tab=schedule"),
        },
    }
    .render())
}

/// The browser's day and timezone.
#[laravel::query]
#[derive(Debug, Default)]
pub struct DayQuery {
    date: String,
    #[serde(default)]
    timezone: String,
}

fn resolve(builder: &Builder, date: &str, timezone: &str) -> laravel::Result<Day> {
    builder.day(date, &browser_zone(timezone)).or_abort(422)
}

/// `getScheduleForDate()`.
pub async fn day(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<DayQuery>,
) -> laravel::Result<Json<Vec<Programme>>> {
    let (_, builder) = builder(&user, id).await?;
    let day = resolve(&builder, &query.date, &query.timezone)?;
    Ok(Json(builder.schedule(&day).await?))
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct MediaQuery {
    #[serde(default)]
    all: bool,
    #[serde(default)]
    search: String,
    #[serde(default)]
    page: Option<u64>,
}

/// `getMediaPool()`.
pub async fn media(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<MediaQuery>,
) -> laravel::Result<Json<MediaPool>> {
    let (_, builder) = builder(&user, id).await?;
    let page = query.page.unwrap_or(1).max(1);
    Ok(Json(builder.media_pool(query.all, &query.search, page).await?))
}

/// `getNowPlaying()`.
pub async fn now_playing(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Json<NowPlaying>> {
    let (_, builder) = builder(&user, id).await?;
    Ok(Json(builder.now_playing().await?))
}

#[laravel::input]
#[validate(anyone)]
pub struct AddInput {
    #[validate(required)]
    date: String,
    #[serde(default)]
    timezone: String,
    #[validate(required)]
    contentable_type: String,
    #[validate(required)]
    contentable_id: i64,
    /// Inserts after this programme instead of at the end of the day.
    #[serde(default)]
    after: Option<i64>,
}

/// `addProgramme()` and `insertAfterProgramme()`.
pub async fn add(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<AddInput>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    let day = resolve(&builder, &input.date, &input.timezone)?;
    let Some(item) = builder
        .find_contentable(&input.contentable_type, input.contentable_id)
        .await?
    else {
        return Ok(Json(Outcome {
            toast: toast("danger", lang::get("Content not found")),
            ..Outcome::default()
        }));
    };
    if let Added::ProgrammeMissing = builder.add(&day, &item, input.after).await? {
        return Ok(Json(Outcome {
            toast: toast("danger", lang::get("Programme not found")),
            ..Outcome::default()
        }));
    }
    Ok(Json(Outcome {
        success: true,
        programmes: Some(builder.schedule(&day).await?),
        toast: None,
    }))
}

#[laravel::input]
#[validate(anyone)]
pub struct ReorderInput {
    #[validate(required)]
    date: String,
    #[serde(default)]
    timezone: String,
    #[serde(default)]
    order: Vec<i64>,
}

/// `reorderProgrammes()`.
pub async fn reorder(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ReorderInput>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    let day = resolve(&builder, &input.date, &input.timezone)?;
    builder.reorder(&day, &input.order).await?;
    Ok(Json(Outcome {
        success: true,
        programmes: Some(builder.schedule(&day).await?),
        toast: None,
    }))
}

#[laravel::input]
#[validate(anyone)]
pub struct PinInput {
    #[validate(required)]
    date: String,
    #[serde(default)]
    timezone: String,
    /// `H:i` in the browser's timezone; empty unpins.
    #[serde(default)]
    time: Option<String>,
}

/// `pinProgrammeTime()`.
pub async fn pin(
    Authenticated(user): Authenticated<User>,
    Params((id, programme)): Params<(i64, i64)>,
    Valid(input): Valid<PinInput>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    let day = resolve(&builder, &input.date, &input.timezone)?;
    if !builder.pin(&day, programme, input.time.as_deref()).await? {
        return Ok(Json(Outcome::default()));
    }
    Ok(Json(Outcome {
        success: true,
        programmes: Some(builder.schedule(&day).await?),
        toast: None,
    }))
}

/// `removeProgramme()`.
pub async fn remove(
    Authenticated(user): Authenticated<User>,
    Params((id, programme)): Params<(i64, i64)>,
    Query(query): Query<DayQuery>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    let day = resolve(&builder, &query.date, &query.timezone)?;
    if !builder.remove(&day, programme).await? {
        return Ok(Json(Outcome::default()));
    }
    Ok(Json(Outcome {
        success: true,
        programmes: Some(builder.schedule(&day).await?),
        toast: toast("success", lang::get("Programme removed")),
    }))
}

#[laravel::input]
#[validate(anyone)]
pub struct DayInput {
    #[validate(required)]
    date: String,
    #[serde(default)]
    timezone: String,
    /// The day Copy Day copies to.
    #[serde(default)]
    target: Option<String>,
}

/// `clearDay()`.
pub async fn clear(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<DayInput>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    let day = resolve(&builder, &input.date, &input.timezone)?;
    let count = builder.clear(&day).await?;
    Ok(Json(Outcome {
        success: true,
        programmes: Some(Vec::new()),
        toast: toast(
            "success",
            lang::trans("Cleared :count programme(s)", &[("count", &count)]),
        ),
    }))
}

/// `copyDaySchedule()`.
pub async fn copy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<DayInput>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    let source = resolve(&builder, &input.date, &input.timezone)?;
    let target_date = input.target.unwrap_or_default();
    let target = resolve(&builder, &target_date, &input.timezone)?;
    let Some(copied) = builder.copy(&source, &target).await? else {
        return Ok(Json(Outcome {
            toast: toast("warning", lang::get("No programmes to copy from this day")),
            ..Outcome::default()
        }));
    };
    Ok(Json(Outcome {
        success: true,
        programmes: Some(builder.schedule(&target).await?),
        toast: toast(
            "success",
            lang::trans(
                "Copied :count programme(s) to :date",
                &[("count", &copied), ("date", &target_date)],
            ),
        ),
    }))
}

/// `applyWeeklyTemplate()`.
pub async fn template(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Json<Outcome>> {
    let (_, builder) = builder(&user, id).await?;
    Ok(Json(match builder.apply_weekly_template().await? {
        Template::OneWeek => Outcome {
            success: true,
            programmes: None,
            toast: toast("info", lang::get("Schedule window is already one week")),
        },
        Template::Empty => Outcome {
            toast: toast("warning", lang::get("No template programmes found in the first week")),
            ..Outcome::default()
        },
        Template::Applied(created) => Outcome {
            success: true,
            programmes: None,
            toast: toast(
                "success",
                lang::trans(
                    "Weekly template applied - :count programmes created",
                    &[("count", &created)],
                ),
            ),
        },
    }))
}
