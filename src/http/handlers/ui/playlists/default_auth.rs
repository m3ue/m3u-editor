//! The "Default Authentication" fields (`DefaultAuthFields`) shared by the Playlist, Custom
//! Playlist, Merged Playlist and Playlist Alias forms: how the owner's own login (their M3U
//! Editor username) is accepted, with the playlist's UUID, a custom password, or not at all.

use laravel::db::{self, col};
use laravel::validation::{Field as InputField, RuleError, ValidationRule};

use crate::http::handlers::ui::resource::{Choice, Field, FormSection, Icon};
use crate::models::PlaylistAuth;

/// `PlaylistCredentialResolver::PLAYLIST_TYPES`' tables.
const PLAYLIST_TABLES: [&str; 4] = ["playlists", "merged_playlists", "custom_playlists", "playlist_aliases"];

/// The "Default Authentication" section.
pub fn section() -> FormSection {
    FormSection::new(
        Some("Default Authentication"),
        vec![
            Field::buttons(
                "default_auth_mode",
                "Default login",
                vec![
                    Choice::new("disabled", "Disabled").icon(Icon::Ban).description(
                        "Only Playlist Auths can access this playlist. Your m3u editor username can no longer log in to its Xtream API, M3U or HDHR outputs.",
                    ),
                    Choice::new("uuid", "UUID as Password").icon(Icon::Fingerprint).description(
                        "Log in with your m3u editor username and this playlist's unique identifier (UUID) as the password.",
                    ),
                    Choice::new("custom", "Custom Password").icon(Icon::KeyRound).description(
                        "Log in with your m3u editor username and the password below. The UUID no longer works as a password, and the M3U and HDHR URLs require these credentials.",
                    ),
                ],
            )
            .default("uuid"),
            Field::password("default_auth_password", "Custom Password")
                .generate_url_safe()
                .visible_when_equals("default_auth_mode", "custom"),
        ],
    )
}

/// `UrlSafeCredential`: nothing that breaks a stream URL's path
/// (`/live/{username}/{password}/{id}.{ext}`).
pub struct UrlSafeCredential;

/// Whether `value`, as a username or password, breaks a stream URL's path.
pub(crate) fn breaks_stream_url(value: &str) -> bool {
    value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '%'))
}

impl ValidationRule for UrlSafeCredential {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(value) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        if breaks_stream_url(value) {
            return Err(field.reject(
                "The :attribute cannot contain spaces or the characters / \\ ? # % because it is embedded in stream URLs.",
            ));
        }
        Ok(())
    }
}

/// `uniquePasswordRule()`: whether another of the owner's Custom Password playlists (of any
/// type) has this password, besides `record` (its table and id), since the owner's name and
/// the password must identify one playlist.
pub async fn password_taken(user_id: i64, password: &str, record: (&str, i64)) -> laravel::Result<bool> {
    for table in PLAYLIST_TABLES {
        let mut query = db::table(table).filter(
            col("user_id").eq(user_id)
                & col("default_auth_mode").eq("custom")
                & col("default_auth_password").eq(password),
        );
        if table == record.0 {
            query = query.filter(col("id").ne(record.1));
        }
        if query.exists().await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The "Assigned Auths" choices of a playlist of any kind (by its morph alias): those assigned
/// to it ("(currently assigned)"), then the owner's that no playlist has. Also the assigned
/// ones' ids.
pub(super) async fn auth_choices(
    morph: &str,
    id: i64,
    user_id: Option<i64>,
) -> laravel::Result<(Vec<Choice>, Vec<String>)> {
    let assigned_ids = assigned_auth_ids(morph, id).await?;
    let taken: Vec<i64> = db::table("authenticatables").pluck("playlist_auth_id").await?;
    let assigned = PlaylistAuth::query()
        .filter(PlaylistAuth::id.is_in(assigned_ids.clone()))
        .order_by(PlaylistAuth::id.asc())
        .get()
        .await?;
    let unassigned = PlaylistAuth::query()
        .filter(PlaylistAuth::user_id.eq(user_id) & PlaylistAuth::id.is_not_in(taken))
        .order_by(PlaylistAuth::id.asc())
        .get()
        .await?;
    let name = |auth: &PlaylistAuth| auth.name.clone().unwrap_or_default();
    let choices = assigned
        .iter()
        .map(|auth| Choice::new(&auth.id.to_string(), &format!("{} (currently assigned)", name(auth))))
        .chain(
            unassigned
                .iter()
                .map(|auth| Choice::new(&auth.id.to_string(), &name(auth))),
        )
        .collect();
    Ok((choices, assigned_ids.iter().map(i64::to_string).collect()))
}

/// The Playlist Auths assigned to a playlist of any kind (`playlistAuths()`).
pub(super) async fn assigned_auth_ids(morph: &str, id: i64) -> laravel::Result<Vec<i64>> {
    db::table("authenticatables")
        .filter(col("authenticatable_type").eq(morph) & col("authenticatable_id").eq(id))
        .order_by(col("playlist_auth_id").asc())
        .pluck("playlist_auth_id")
        .await
}
