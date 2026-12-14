//! Settings > Backups (`ManageBackupSettings`): the automated database backups' schedule and
//! limits.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::rules::Cron;
use crate::http::handlers::ui::resource::{Action, Field, Form, FormSection, FormTab, Icon, Method};
use crate::models::User;
use crate::support::cron::{self, NextRun};
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("auto_backup_database", json!(false)),
        ("auto_backup_database_schedule", Value::Null),
        ("auto_backup_database_max_backups", json!(5)),
        ("auto_backup_database_delete_after_days", json!(0)),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }

    // The schedule's help names its next run
    let schedule = settings.string("auto_backup_database_schedule").unwrap_or_default();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let schedule_help = match cron::next_run(&schedule, &settings.timezone()) {
        NextRun::At(at) => format!("Next scheduled backup: {}", php_date_format::format(&at, &date_format)),
        NextRun::Invalid => r#"Specify the CRON schedule for automatic backups, e.g. "0 3 * * *"."#.to_owned(),
        NextRun::Never => "This schedule is syntactically valid but never occurs on a calendar.".to_owned(),
    };

    let form = Form {
        url: "/settings/backups".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "backups",
            "Backups",
            vec![
                FormSection::new(
                    Some("Automated backups"),
                    vec![
                        Field::toggle("auto_backup_database", "Enable Automatic Database Backups")
                            .help("When enabled, automatic database backups will be created based on the specified schedule.")
                            .column_span_full(),
                        Field::cron("auto_backup_database_schedule", "Backup Schedule")
                            .suffix(settings.timezone_name())
                            .help(&schedule_help)
                            .visible_when("auto_backup_database"),
                        Field::number("auto_backup_database_max_backups", "Max Backups", Some(0), None)
                            .help("Specify the maximum number of backups to keep. Enter 0 for no limit.")
                            .visible_when("auto_backup_database"),
                        Field::number(
                            "auto_backup_database_delete_after_days",
                            "Delete Backups After (Days)",
                            Some(0),
                            None,
                        )
                        .help("Automatically delete backups older than this many days. Enter 0 for no limit.")
                        .visible_when("auto_backup_database"),
                    ],
                )
                .columns(3),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    Ok(SettingsPage {
        title: "Backups".into(),
        page: "backups".into(),
        form,
        header_actions: vec![Action::visit("manage_backups", "Manage Backups", "/backups").icon(Icon::DatabaseBackup)],
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct BackupsForm {
    auto_backup_database: Sometimes<bool>,
    #[validate(Cron, label = "Backup Schedule")]
    auto_backup_database_schedule: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Max Backups")]
    auto_backup_database_max_backups: Sometimes<Option<i64>>,
    #[validate(min_value(0), label = "Delete Backups After (Days)")]
    auto_backup_database_delete_after_days: Sometimes<Option<i64>>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<BackupsForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let mut changes = Changes::default();
    changes.put("auto_backup_database", &input.auto_backup_database);
    changes.put("auto_backup_database_schedule", &input.auto_backup_database_schedule);
    changes.put(
        "auto_backup_database_max_backups",
        &input.auto_backup_database_max_backups,
    );
    changes.put(
        "auto_backup_database_delete_after_days",
        &input.auto_backup_database_delete_after_days,
    );
    changes.save().await?;
    Ok(Redirect::back())
}
