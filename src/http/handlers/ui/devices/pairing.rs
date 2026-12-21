//! Device Pairing (`PairDevice`): the code M3U TV shows, approved with the signed-in user's own
//! Playlist Auths, in order (the app saves each as a playlist and signs in with the first).
//! Open to every user while pairing is on, unlike the rest of the Devices pages.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::ValidRequest;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Choice, Field, Form, FormSection, FormTab, Icon, Method, toast};
use crate::models::User;
use crate::support::php_cache::rate_limiter;
use crate::support::settings::GeneralSettings;

pub(super) fn routes(route: &mut Router) {
    route.get("/devices/pairing", show);
    route.post("/devices/pairing", approve);
}

/// `canAccess()`.
pub(in crate::http::handlers::ui) async fn access() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    laravel::abort_if(!super::pairing_enabled(&settings), 403)
}

/// `normalizeUserCode()`: "xkqp9f3t", "xkqp 9f3t" and "XKQP-9F3T" all read "XKQP-9F3T".
fn normalize_user_code(code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_uppercase();
    if normalized.len() == 8 {
        format!("{}-{}", &normalized[..4], &normalized[4..])
    } else {
        normalized
    }
}

/// The page.
#[derive(Page)]
#[page("devices/Pairing")]
pub struct Pairing {
    form: Form,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct PairingQuery {
    code: Option<String>,
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<PairingQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access().await?;
    let auths: Vec<(i64, String)> = db::table("playlist_auths")
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .get()
        .await?;
    let fields = vec![
        Field::text("user_code", "Device Code").placeholder("XXXX-XXXX"),
        Field::multi_select(
            "playlist_auth_ids",
            "Grant Access As",
            auths
                .iter()
                .map(|(id, name)| Choice::new(&id.to_string(), name))
                .collect(),
        )
        .reorderable()
        .link("Manage Auth", "/playlist-auths")
        .help("M3U TV saves each credential as a playlist, in this order, and signs in with the first one."),
    ];
    let form = Form {
        url: "/devices/pairing".to_owned(),
        method: Method::Post,
        tabs: vec![FormTab {
            name: "pair".to_owned(),
            label: "Pair a Device".to_owned(),
            icon: Some(Icon::QrCode),
            sections: vec![FormSection::new(Some("Pair a Device"), fields).description(
                "Enter the code shown on M3U TV, or scan its QR code with your phone, then choose which credentials to sign it in with.",
            )],
        }],
        values: BTreeMap::from([
            (
                "user_code".to_owned(),
                json!(normalize_user_code(query.code.as_deref().unwrap_or_default())),
            ),
            ("playlist_auth_ids".to_owned(), json!([])),
        ]),
        submit_label: "Pair Device".to_owned(),
    }
    .rules_from::<PairInput>();
    Ok(Pairing { form }.render())
}

#[laravel::input]
#[validate(anyone)]
pub struct PairInput {
    #[validate(required, max_length(12), label = "Device Code")]
    user_code: String,
    #[serde(default)]
    #[validate(required, min_items(1), distinct, label = "Grant Access As")]
    playlist_auth_ids: Vec<String>,
}

#[derive(db::FromRow)]
struct Pending {
    id: i64,
    expires_at: Timestamp,
}

/// `approve()`.
pub async fn approve(
    Authenticated(user): Authenticated<User>,
    input: ValidRequest<PairInput>,
) -> laravel::Result<Redirect> {
    access().await?;
    let limiter = format!("device-pairing-attempts:{}", user.id);
    let now = Timestamp::now();
    if rate_limiter::too_many_attempts(&limiter, 10).await {
        toast(
            "danger",
            "Too many attempts",
            Some("Please wait a few minutes before trying again."),
        )?;
        return Ok(Redirect::back());
    }
    let user_code = normalize_user_code(&input.user_code);
    let pending: Option<Pending> = db::table("device_authorizations")
        .select(["id", "expires_at"])
        .filter(col("user_code").eq(user_code.as_str()) & col("status").eq("pending"))
        .first()
        .await?;
    let wall_now = fresh_timestamp().await?;
    let Some(pending) = pending.filter(|pending| wall_now.as_second() < pending.expires_at.as_second()) else {
        rate_limiter::hit(&limiter, 600, now).await;
        // `$deviceAuth?->delete()`: an expired pairing goes
        db::table("device_authorizations")
            .filter(col("user_code").eq(user_code.as_str()) & col("status").eq("pending"))
            .delete()
            .await?;
        toast("error", "Invalid or expired code", None)?;
        return Ok(Redirect::back());
    };

    let mut ids: Vec<i64> = Vec::new();
    for id in input
        .playlist_auth_ids
        .iter()
        .filter_map(|id| id.trim().parse::<i64>().ok())
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let owned = if ids.is_empty() {
        0
    } else {
        db::table("playlist_auths")
            .filter(col("id").is_in(ids.clone()) & col("user_id").eq(user.id))
            .count()
            .await?
    };
    if ids.is_empty() || owned as usize != ids.len() {
        rate_limiter::hit(&limiter, 600, now).await;
        toast("error", "Invalid or expired code", None)?;
        return Ok(Redirect::back());
    }

    db::table("device_authorizations")
        .filter(col("id").eq(pending.id))
        .update(
            Values::new()
                .set("status", "approved")
                .set("playlist_auth_id", ids[0])
                .set("playlist_auth_ids", json!(ids))
                .set("approved_by_user_id", user.id)
                .set("approved_ip", input.request().ip().to_string())
                .set("updated_at", wall_now),
        )
        .await?;
    rate_limiter::clear(&limiter).await;
    toast(
        "success",
        "Device paired",
        Some("The TV should connect automatically within a few seconds."),
    )?;
    Ok(Redirect::to("/devices/pairing"))
}

#[cfg(test)]
mod tests {
    use super::normalize_user_code;

    #[test]
    fn user_codes_normalize_to_two_dashed_halves() {
        assert_eq!(normalize_user_code("xkqp9f3t"), "XKQP-9F3T");
        assert_eq!(normalize_user_code("xkqp 9f3t"), "XKQP-9F3T");
        assert_eq!(normalize_user_code("XKQP-9F3T"), "XKQP-9F3T");
        assert_eq!(normalize_user_code("abc"), "ABC");
    }
}
