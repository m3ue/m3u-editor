//! The user's notifications (Filament's database notifications): the `notifications` rows jobs
//! write through `crate::notifications`, which the header's bell lists, newest first, and marks
//! read or clears.

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde::Serialize;
use serde_json::Value;

use crate::http::handlers::ui::resource::list::{fresh_timestamp, since};
use crate::models::User;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, strings};

/// The most the bell lists.
const LIMIT: u64 = 50;

#[derive(Serialize)]
pub struct Item {
    id: String,
    title: String,
    body: Option<String>,
    /// `success`, `danger`, `warning` or `info`.
    status: Option<String>,
    /// The page it opens.
    link: Option<Link>,
    read: bool,
    ago: String,
}

#[derive(Serialize)]
pub struct Link {
    label: String,
    url: String,
}

#[derive(Serialize)]
pub struct Feed {
    unread: i64,
    items: Vec<Item>,
}

#[derive(db::FromRow)]
struct Row {
    id: String,
    data: Value,
    read_at: Option<Timestamp>,
    created_at: Option<Timestamp>,
}

/// The user's rows (`$user->notifications()`).
fn owned(user: &User) -> db::Builder {
    db::table("notifications")
        .filter(col("notifiable_type").eq("App\\Models\\User"))
        .filter(col("notifiable_id").eq(user.id))
}

/// One of the user's rows, by its UUID (compared as text: the column is a `uuid`).
fn one(user: &User, id: &str) -> db::Builder {
    let id = id.to_owned();
    owned(user).filter(db::raw!("id::text = {id}"))
}

/// A notification's text, without the markup a body may carry.
fn text(data: &Value, key: &str) -> Option<String> {
    data.get(key)
        .and_then(Value::as_str)
        .map(|value| strings::strip_tags(value).trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A notification's button to one of the app's pages (`Notification::link`).
fn link(data: &Value) -> Option<Link> {
    let action = data.get("actions")?.get(0)?;
    let url = action.get("url")?.as_str()?;
    (url.starts_with('/') && !url.starts_with("//")).then_some(Link {
        label: text(action, "label")?,
        url: url.to_owned(),
    })
}

async fn feed(user: &User) -> laravel::Result<Feed> {
    let rows: Vec<Row> = owned(user)
        .select([
            db::raw!("id::text AS id"),
            db::raw!("data"),
            db::raw!("read_at"),
            db::raw!("created_at"),
        ])
        .order_by(col("created_at").desc())
        .limit(LIMIT)
        .get()
        .await?;
    let unread = owned(user).filter(col("read_at").is_null()).count().await? as i64;
    let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));
    let now = Timestamp::now();
    Ok(Feed {
        unread,
        items: rows
            .into_iter()
            .map(|row| Item {
                title: text(&row.data, "title").unwrap_or_default(),
                body: text(&row.data, "body"),
                status: row.data.get("status").and_then(Value::as_str).map(str::to_owned),
                link: link(&row.data),
                read: row.read_at.is_some(),
                ago: row.created_at.map(|at| since(at, now, &timezone)).unwrap_or_default(),
                id: row.id,
            })
            .collect(),
    })
}

/// The bell's list and unread count.
pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Feed>> {
    Ok(Json(feed(&user).await?))
}

/// "Mark as read" on one.
pub async fn read(Authenticated(user): Authenticated<User>, Params(id): Params<String>) -> laravel::Result<Json<Feed>> {
    let now = fresh_timestamp().await?;
    one(&user, &id)
        .filter(col("read_at").is_null())
        .update(Values::new().set("read_at", now).set("updated_at", now))
        .await?;
    Ok(Json(feed(&user).await?))
}

/// "Mark all as read".
pub async fn read_all(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Feed>> {
    let now = fresh_timestamp().await?;
    owned(&user)
        .filter(col("read_at").is_null())
        .update(Values::new().set("read_at", now).set("updated_at", now))
        .await?;
    Ok(Json(feed(&user).await?))
}

/// Dismisses one.
pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<String>,
) -> laravel::Result<Json<Feed>> {
    one(&user, &id).delete().await?;
    Ok(Json(feed(&user).await?))
}

/// "Clear": every one of the user's.
pub async fn clear(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Feed>> {
    owned(&user).delete().await?;
    Ok(Json(feed(&user).await?))
}
