//! Devices, the old panel's Devices cluster: Registered Devices (`registered`, admins only,
//! while the push relay is on) and Device Pairing (`pairing`, every user, while pairing and
//! the enhanced Xtream API output are on) and Settings Profiles (`profiles`, admins only, while
//! the enhanced Xtream API output is on) and Home Screens (`home_screens`, gated as Settings
//! Profiles are).

mod home_screens;
pub(super) mod pairing;
pub(super) mod profiles;
pub(super) mod registered;

use laravel::auth::Authenticated;
use laravel::prelude::*;

use super::gate::{Section, any_user, gate};
use crate::http::access::OpenTo;
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/devices", index).open_to(any_user());
    route
        .open_to(gate(Section::RegisteredDevices))
        .group(registered::routes);
    route.open_to(gate(Section::DevicePairing)).group(pairing::routes);
    route.open_to(gate(Section::DeviceProfiles)).group(|route| {
        profiles::routes(route);
        home_screens::routes(route);
    });
}

/// `TvDeviceResource::isPushRelayEnabled()`.
fn push_relay_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("push_relay_enabled", true)
}

/// `TvDeviceResource::isDevicePairingEnabled()`.
fn pairing_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("device_pairing_enabled", true) && settings.bool("app_output_enabled", true)
}

/// The cluster's first page the user may open.
pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    let settings = GeneralSettings::load().await?;
    if user.is_admin && push_relay_enabled(&settings) {
        return Ok(Redirect::to("/devices/registered"));
    }
    if pairing_enabled(&settings) {
        return Ok(Redirect::to("/devices/pairing"));
    }
    if user.is_admin && settings.bool("app_output_enabled", true) {
        return Ok(Redirect::to("/devices/profiles"));
    }
    Err(laravel::abort_with(403, "This action is unauthorized."))
}
