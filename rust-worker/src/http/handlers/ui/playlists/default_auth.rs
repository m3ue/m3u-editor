//! The "Default Authentication" fields (`DefaultAuthFields`) shared by the Playlist, Custom
//! Playlist, Merged Playlist and Playlist Alias forms: how the owner's own login (their M3U
//! Editor username) is accepted, with the playlist's UUID, a custom password, or not at all.

use laravel::db::{self, col};
use laravel::validation::{Field as InputField, RuleError, ValidationRule};

use crate::http::handlers::ui::resource::{Choice, Field, FormSection, Icon};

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
                .required()
                .generate_url_safe()
                .visible_when_equals("default_auth_mode", "custom"),
        ],
    )
}

/// `UrlSafeCredential`: nothing that breaks a stream URL's path
/// (`/live/{username}/{password}/{id}.{ext}`).
pub struct UrlSafeCredential;

impl ValidationRule for UrlSafeCredential {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(value) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        if value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '%'))
        {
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
