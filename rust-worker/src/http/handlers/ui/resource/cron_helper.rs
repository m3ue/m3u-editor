//! The cron helper (`CronHelperAction`), for any cron field: an expression's description and
//! next runs, which the helper's panel asks for as the user types and previews.

use laravel::prelude::*;
use serde::Serialize;

use crate::support::cron;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

#[laravel::query]
pub struct Preview {
    expression: Option<String>,
}

/// What the helper shows for an expression.
#[derive(Serialize)]
pub struct Schedule {
    valid: bool,
    /// `CronService::describe()`, or the format when it isn't valid.
    description: String,
    /// `CronService::nextRuns($expression, 5)`.
    runs: Vec<String>,
}

pub async fn show(Query(query): Query<Preview>) -> laravel::Result<Json<Schedule>> {
    let expression = query.expression.unwrap_or_default();
    let expression = expression.trim();
    let timezone = GeneralSettings::load().await?.timezone();
    let valid = !expression.is_empty() && cron::next_run(expression, &timezone) != cron::NextRun::Invalid;
    Ok(Json(Schedule {
        valid,
        description: if valid {
            cron::describe(expression)
        } else {
            lang::trans("Format: minute  hour  day  month  weekday", &[])
        },
        runs: if valid {
            cron::next_runs(expression, &timezone, 5)
                .iter()
                .map(|at| crate::support::php_date_format::format(at, r"D, M j Y \a\t H:i"))
                .collect()
        } else {
            Vec::new()
        },
    }))
}
