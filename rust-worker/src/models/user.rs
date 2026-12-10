use laravel::auth::{Authenticatable, RememberToken};
use laravel::hash::PasswordHash;
use laravel::model::model;
use serde_json::Value;

/// A user who signs in to the UI (`App\Models\User`). Passwords are the editor's bcrypt hashes,
/// so the same login works in both apps.
// OutputUser carries the `App\Models\User` morph name
#[model(table = "users")]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub avatar_url: Option<String>,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    /// Filament's app (TOTP) authentication secret, encrypted with the app key.
    #[serde(skip)]
    pub app_authentication_secret: Option<String>,
    pub permissions: Option<Value>,
    pub must_change_password: bool,
    pub is_admin: bool,
    pub locale: Option<String>,
}
