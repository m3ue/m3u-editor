//! The UUID-shaped channel ids the Dispatcharr API lists, one set per login: the channel and
//! the login that listed it, encrypted with the app key. `/proxy/ts/stream/{uuid}` takes no
//! other credentials, so an id plays only while its login still works. The same login always
//! gets the same ids, since clients keep them.
//!
//! One AES-256 block: the login's kind (1 byte), its id (5), the channel's id (5) and a
//! fingerprint of the username and password (5), which a changed password no longer matches.

use aes::Aes256;
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt};
use hmac::{Hmac, KeyInit, Mac};
use laravel::time::Timestamp;
use sha2::Sha256;

use super::login::{self, AuthMethod, Login};
use crate::models::{OutputPlaylistAlias, PlaylistAuth};
use crate::playlist::output::{self, Kind, auth};
use crate::support::hash;

const PLAYLIST_AUTH: u8 = 1;
const ALIAS_AUTH: u8 = 2;
/// The owner's default login, one per kind of playlist.
const DEFAULT_LOGINS: [(u8, Kind); 4] = [
    (3, Kind::Standard),
    (4, Kind::Custom),
    (5, Kind::Merged),
    (6, Kind::Alias),
];

type Fingerprint = [u8; 5];

/// Gives a login's channels their ids.
pub struct StreamIds {
    cipher: Aes256,
    kind: u8,
    login_id: i64,
    fingerprint: Fingerprint,
}

impl StreamIds {
    pub fn of(login: &Login) -> Option<Self> {
        let (kind, login_id) = identity(login)?;
        Some(Self::new(
            &hash::app_key_bytes(),
            kind,
            login_id,
            &login.username,
            &login.password,
        ))
    }

    fn new(key: &[u8], kind: u8, login_id: i64, username: &str, password: &str) -> Self {
        Self {
            cipher: cipher(key),
            kind,
            login_id,
            fingerprint: fingerprint(key, username, password),
        }
    }

    pub fn id(&self, channel_id: i64) -> String {
        let mut bytes = [0; 16];
        bytes[0] = self.kind;
        bytes[1..6].copy_from_slice(&self.login_id.to_be_bytes()[3..]);
        bytes[6..11].copy_from_slice(&channel_id.to_be_bytes()[3..]);
        bytes[11..].copy_from_slice(&self.fingerprint);
        let mut block = bytes.into();
        self.cipher.encrypt_block(&mut block);
        let hex = hex::encode(block);
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    }
}

/// The login an id was given to, if it still works, and the channel it names.
pub async fn resolve(id: &str, now: Timestamp) -> laravel::Result<Option<(Login, i64)>> {
    let Some(bytes) = hex::decode(id.replace('-', ""))
        .ok()
        .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
    else {
        return Ok(None);
    };
    let key = hash::app_key_bytes();
    let mut block = bytes.into();
    cipher(&key).decrypt_block(&mut block);
    let bytes: [u8; 16] = block.into();
    let number = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0_i64, |number, byte| (number << 8) | i64::from(*byte))
    };
    let (kind, login_id, channel_id) = (bytes[0], number(&bytes[1..6]), number(&bytes[6..11]));

    for (username, password) in current_credentials(kind, login_id).await? {
        if fingerprint(&key, &username, &password) == bytes[11..]
            && let Some(login) = login::credentials(&username, &password, now).await?
            && identity(&login) == Some((kind, login_id))
        {
            return Ok(Some((login, channel_id)));
        }
    }
    Ok(None)
}

fn identity(login: &Login) -> Option<(u8, i64)> {
    match login.method {
        AuthMethod::PlaylistAuth => login.playlist_auth.as_ref().map(|auth| (PLAYLIST_AUTH, auth.id)),
        AuthMethod::AliasAuth => Some((ALIAS_AUTH, login.playlist.id)),
        AuthMethod::OwnerAuth => DEFAULT_LOGINS
            .iter()
            .find(|(_, kind)| *kind == login.playlist.kind)
            .map(|(byte, _)| (*byte, login.playlist.id)),
    }
}

/// The usernames and passwords a login can be made with now.
async fn current_credentials(kind: u8, login_id: i64) -> laravel::Result<Vec<(String, String)>> {
    match kind {
        PLAYLIST_AUTH => Ok(PlaylistAuth::query()
            .find(login_id)
            .await?
            .map(|auth| (auth.username, auth.password))
            .into_iter()
            .collect()),
        ALIAS_AUTH => Ok(OutputPlaylistAlias::query()
            .find(login_id)
            .await?
            .and_then(|alias| alias.username.zip(alias.password))
            .into_iter()
            .collect()),
        _ => {
            let Some((_, kind)) = DEFAULT_LOGINS.iter().find(|(byte, _)| *byte == kind) else {
                return Ok(Vec::new());
            };
            let Some(playlist) = output::find(*kind, login_id).await? else {
                return Ok(Vec::new());
            };
            let internal = playlist.owner.as_ref().map(|owner| {
                let token = login::internal_token(&playlist.uuid, playlist.internal_auth_secret.as_deref());
                (owner.name.clone(), token)
            });
            Ok(auth::default_credentials(&playlist)
                .map(|credentials| (credentials.username, credentials.password))
                .into_iter()
                .chain(internal)
                .collect())
        }
    }
}

fn cipher(key: &[u8]) -> Aes256 {
    Aes256::new(&hmac(key, &["dispatcharr-stream-id"]).into())
}

fn fingerprint(key: &[u8], username: &str, password: &str) -> Fingerprint {
    let mac = hmac(key, &["dispatcharr-login:", username, "\0", password]);
    [mac[0], mac[1], mac[2], mac[3], mac[4]]
}

fn hmac(key: &[u8], parts: &[&str]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    for part in parts {
        mac.update(part.as_bytes());
    }
    mac.finalize().into_bytes().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PHP app gives the same ids, so moving over from it keeps them.
    #[test]
    fn gives_the_ids_the_php_app_gives() {
        let ids = StreamIds::new(&[b'k'; 32], PLAYLIST_AUTH, 7, "den", "secret");
        assert_eq!(ids.id(42), "1ff06db7-b57d-ec4f-4d6d-545f57f0f901");
        assert_ne!(ids.id(42), ids.id(43));
    }
}
