//! The header's WAN address (the panel's `external-ip-display`), fetched after the page loads so
//! no page waits on the address lookups.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use serde::Serialize;

use crate::models::User;
use crate::support::external_ip;
use crate::support::settings::GeneralSettings;

#[derive(Serialize)]
pub struct ExternalIp {
    ip: String,
}

/// The address, while General's "Output WAN address in menu" is on.
pub async fn show(Authenticated(_user): Authenticated<User>) -> laravel::Result<Json<ExternalIp>> {
    shown().await?;
    Ok(Json(ExternalIp {
        ip: external_ip::with_fallback().await?,
    }))
}

/// `POST /admin/refresh-external-ip`: look the address up again.
pub async fn refresh(Authenticated(_user): Authenticated<User>) -> laravel::Result<Json<ExternalIp>> {
    shown().await?;
    external_ip::clear().await?;
    Ok(Json(ExternalIp {
        ip: external_ip::with_fallback().await?,
    }))
}

async fn shown() -> laravel::Result<()> {
    GeneralSettings::load()
        .await?
        .bool("output_wan_address", false)
        .then_some(())
        .or_abort(404)
}
