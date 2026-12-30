//! Personal access tokens, which authenticate the session guard's users on requests without a
//! session, such as a mobile app's.

use std::collections::BTreeSet;

use serde::{Serialize, Serializer};

use super::Registry;
use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};

/// Limit the scopes of the test user on this request.
///
/// # Panics
///
/// Panics if the test hasn't set a user with `acting_as`.
#[track_caller]
pub fn limit_scopes(extensions: &mut http::Extensions, scopes: impl IntoIterator<Item = impl AsRef<str>>) {
    assert!(
        extensions
            .get::<super::ErasedRequestUser>()
            .is_some_and(|user| user.acting_as),
        "`with_scopes` limits the `acting_as` user: call `acting_as(&user)` first"
    );
    extensions.insert(names(scopes).collect::<Scopes>());
}

/// Require token scopes in addition to the user's normal permissions. Pair it with
/// [`Authenticate`](super::Authenticate); a token without the required scopes gets a `403` with a
/// `WWW-Authenticate` challenge naming the scopes, and guests get a `401`. Sessions have every
/// scope.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn index() {}
/// # fn routes(route: &mut Router) {
/// use laravel::auth::{Authenticate, RequireScopes};
///
/// route
///     .get("/orders", index)
///     .middleware(Authenticate)
///     .middleware(RequireScopes::all(["orders:read"]));
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct RequireScopes(Requirement);

#[derive(Debug, Clone)]
enum Requirement {
    All(Vec<String>),
    Any(Vec<String>),
}

impl RequireScopes {
    /// Require every listed scope.
    pub fn all(scopes: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self(Requirement::All(names(scopes).collect()))
    }

    /// Require at least one listed scope.
    pub fn any(scopes: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self(Requirement::Any(names(scopes).collect()))
    }
}

fn names(scopes: impl IntoIterator<Item = impl AsRef<str>>) -> impl Iterator<Item = String> {
    scopes.into_iter().map(|scope| scope.as_ref().to_owned())
}

impl Middleware for RequireScopes {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let (Requirement::All(required) | Requirement::Any(required)) = &self.0;
        let (scopes, custom_guard) = match request.extension::<super::ErasedRequestUser>() {
            Some(user) => (
                request.extension::<Scopes>().cloned().unwrap_or(Scopes::All),
                !user.acting_as,
            ),
            None => {
                let registry = Registry::of(&request).await?;
                let scopes = registry
                    .guard()?
                    .scopes(&request)
                    .await?
                    .ok_or_else(|| super::middleware::reject_guest_for_scopes(request.parts(), required))?;
                (scopes, false)
            }
        };
        let allowed = match &self.0 {
            Requirement::All(required) => required.iter().all(|scope| scopes.allows(scope)),
            Requirement::Any(required) => required.iter().any(|scope| scopes.allows(scope)),
        };
        if allowed {
            return Ok(next.run(request).await);
        }

        let error = crate::abort_with(403, "Invalid scope provided.");
        if custom_guard {
            return Err(error);
        }

        let registry = Registry::of(&request).await?;
        if !registry.accepts_tokens(&request.parts().extensions) {
            return Err(error);
        }

        Err(error.with_header(
            http::header::WWW_AUTHENTICATE,
            challenge(Some("insufficient_scope"), required),
        ))
    }
}

/// A `Bearer` challenge with an error code and the scopes that the route needs. The scopes are
/// separated by spaces inside a quoted string, so it names none when one can't be written there.
pub(super) fn challenge(error: Option<&str>, scopes: &[String]) -> String {
    let nameable = |scope: &String| {
        !scope.is_empty()
            && scope
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
    };
    let mut parameters = Vec::new();
    if let Some(error) = error {
        parameters.push(format!(r#"error="{error}""#));
    }
    if !scopes.is_empty() && scopes.iter().all(nameable) {
        parameters.push(format!(r#"scope="{}""#, scopes.join(" ")));
    }
    if parameters.is_empty() {
        return "Bearer".to_owned();
    }

    format!("Bearer {}", parameters.join(", "))
}

/// What a token may do: every scope, or only the scopes listed. Scopes are strings that
/// the application chooses, such as `orders:read`.
///
/// It serializes as the list, with `["*"]` for every scope, and it collects from a list in the
/// same way:
///
/// ```
/// use laravel::auth::Scopes;
///
/// assert_eq!(["*"].into_iter().collect::<Scopes>(), Scopes::All);
/// assert!(["orders:read"].into_iter().collect::<Scopes>().allows("orders:read"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scopes {
    /// Every scope.
    All,
    /// Only these scopes.
    Only(BTreeSet<String>),
}

impl Scopes {
    /// Whether these scopes include `scope`.
    #[must_use]
    pub fn allows(&self, scope: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(scopes) => scopes.contains(scope),
        }
    }
}

impl<S: Into<String>> FromIterator<S> for Scopes {
    fn from_iter<I: IntoIterator<Item = S>>(scopes: I) -> Self {
        let scopes: BTreeSet<String> = scopes.into_iter().map(Into::into).collect();

        if scopes.contains("*") {
            Self::All
        } else {
            Self::Only(scopes)
        }
    }
}

impl Serialize for Scopes {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::All => ["*"].serialize(serializer),
            Self::Only(scopes) => scopes.serialize(serializer),
        }
    }
}

#[cfg(feature = "database")]
pub(super) use self::personal::{Bearer, authenticate};
#[cfg(feature = "database")]
pub use self::personal::{
    Credential, NewAccessToken, PendingAccessToken, PersonalAccessToken, TokenConfig, TokenInsert, TokenStore,
};

#[cfg(feature = "database")]
mod personal {
    use std::fmt;

    use futures_util::future::BoxFuture;
    use jiff::{SignedDuration, ZonedDateTimeArithmetic};
    use serde::Serialize;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;

    use super::{Scopes, names};
    use crate::auth::{Authenticatable, Provider, Registry};
    use crate::error::Result;
    use crate::str::try_random;
    use crate::time::Timestamp;

    /// The settings of personal access tokens, which [`AuthConfig::tokens`](crate::auth::AuthConfig::tokens)
    /// turns on.
    #[derive(Debug, Clone, Default)]
    pub struct TokenConfig {
        prefix: String,
    }

    impl TokenConfig {
        /// Start new tokens with `prefix`, such as `acme_`, so a secret scanner can recognize them.
        /// Changing the prefix doesn't invalidate existing tokens.
        ///
        /// # Panics
        ///
        /// Panics if the prefix contains characters outside the bearer token alphabet.
        #[track_caller]
        pub fn prefix(&mut self, prefix: impl Into<String>) -> &mut Self {
            self.prefix = prefix.into();
            assert!(
                self.prefix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte)),
                "a token prefix may contain only ASCII letters, digits, and -._~+/"
            );
            self
        }
    }

    /// A personal access token's name, scopes, and timestamps. You can serialize it into a page
    /// or response without exposing the credential or its hash.
    ///
    /// Get one for its owner with [`find`](Self::find), [`of`](Self::of),
    /// [`create`](Self::create), or [`Auth::token`](crate::auth::Auth::token). Every token belongs to a
    /// user of the session guard's type.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database")] mod example {
    /// # use laravel::auth::{Authenticatable, PersonalAccessToken};
    /// # #[derive(Clone, Authenticatable)] pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// use laravel::time::ToSpan;
    ///
    /// async fn issue(user: &User) -> laravel::Result<String> {
    ///     let token = PersonalAccessToken::create(user, "Deploy script")
    ///         .scopes(["deployments:create"])
    ///         .expires_in(30.days())
    ///         .await?;
    ///
    ///     Ok(token.plain_text().to_owned())
    /// }
    /// # }
    /// ```
    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    pub struct PersonalAccessToken {
        /// The token's ID in the `personal_access_tokens` table.
        pub id: i64,
        /// The name it was created with, such as the device it was issued to.
        pub name: String,
        /// What the token may do.
        pub scopes: Scopes,
        /// When the token last authenticated a request, to the minute.
        pub last_used_at: Option<Timestamp>,
        /// When the token stops working. `None` for a token that doesn't expire.
        pub expires_at: Option<Timestamp>,
        /// When the token was created.
        pub created_at: Timestamp,
    }

    impl PersonalAccessToken {
        /// Whether the token has the scope, such as `orders:create`.
        pub fn can(&self, scope: impl AsRef<str>) -> bool {
            self.scopes.allows(scope.as_ref())
        }
    }

    /// A token just created, with the plain text that the client sends in its `Authorization`
    /// header. Show the plain text once: only its hash is stored.
    ///
    /// Its `Debug` leaves the plain text out, and it doesn't implement `Serialize`, so the plain text
    /// reaches a response only through [`plain_text`](Self::plain_text).
    pub struct NewAccessToken {
        token: PersonalAccessToken,
        plain_text: String,
    }

    impl NewAccessToken {
        /// The token that the client sends: the [prefix](TokenConfig::prefix), then 59 letters and
        /// digits that hold the token's ID, 40 random characters, and a CRC-32 checksum.
        #[must_use]
        pub fn plain_text(&self) -> &str {
            &self.plain_text
        }

        /// The stored token.
        #[must_use]
        pub const fn token(&self) -> &PersonalAccessToken {
            &self.token
        }

        /// The stored token, without the plain text.
        #[must_use]
        pub fn into_token(self) -> PersonalAccessToken {
            self.token
        }
    }

    impl fmt::Debug for NewAccessToken {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("NewAccessToken")
                .field("token", &self.token)
                .finish_non_exhaustive()
        }
    }

    /// How many base62 digits hold a token's ID: enough for every positive `BIGINT`.
    const ID_LENGTH: usize = 11;

    /// How many random letters and digits a token has, after its ID.
    const ENTROPY: usize = 40;

    /// How many hex digits hold the CRC-32 that ends a token.
    const CHECKSUM: usize = 8;

    const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    /// How old `last_used_at` may get before a request updates it, so a busy client doesn't write
    /// on every request.
    const LAST_USED_RESOLUTION: SignedDuration = SignedDuration::from_mins(1);

    /// The database operations that the framework supplies to the HTTP layer.
    pub trait TokenStore: Send + Sync {
        fn insert(&self, token: TokenInsert) -> BoxFuture<'_, Result<PersonalAccessToken>>;
        fn owned(&self, owner: Value) -> BoxFuture<'_, Result<Vec<PersonalAccessToken>>>;
        fn find(&self, owner: Value, id: i64) -> BoxFuture<'_, Result<Option<PersonalAccessToken>>>;
        fn revoke(&self, id: i64) -> BoxFuture<'_, Result<()>>;
        fn revoke_all(&self, owner: Value) -> BoxFuture<'_, Result<u64>>;
        fn lookup(&self, id: i64) -> BoxFuture<'_, Result<Option<Credential>>>;
        fn touch(&self, id: i64, now: Timestamp) -> BoxFuture<'_, Result<()>>;
    }

    #[derive(Debug)]
    pub struct TokenInsert {
        pub user_id: Value,
        pub name: String,
        pub hash: String,
        pub scopes: Scopes,
        pub expires_at: Option<Timestamp>,
        pub created_at: Timestamp,
    }

    #[derive(Debug)]
    pub struct Credential {
        pub user_id: Value,
        pub hash: String,
        pub token: PersonalAccessToken,
    }

    async fn owner<U: Authenticatable>(user: &U) -> Result<serde_json::Value> {
        crate::resolve::<Registry>().await?.tokens::<U>()?;

        Ok(serde_json::to_value(user.auth_id())?)
    }

    impl PersonalAccessToken {
        /// Create a token for `user`, named `name`, such as the device it's for. Await the result
        /// to store the token. It has every scope and never expires, unless
        /// [`scopes`](PendingAccessToken::scopes) and
        /// [`expires_in`](PendingAccessToken::expires_in) say otherwise.
        ///
        /// # Errors
        ///
        /// Fails when the token can't be stored, or with a server error when tokens are off or
        /// `U` isn't the session guard's user type.
        pub fn create<U: Authenticatable>(user: &U, name: impl Into<String>) -> PendingAccessToken<'_, U> {
            PendingAccessToken {
                user,
                name: name.into(),
                scopes: Scopes::All,
                expires_in: None,
            }
        }

        /// The user's tokens, oldest first, including expired ones.
        ///
        /// # Errors
        ///
        /// Fails when the tokens can't be read, or as [`create`](Self::create) does.
        pub async fn of<U: Authenticatable>(user: &U) -> Result<Vec<Self>> {
            let user_id = owner(user).await?;
            crate::resolve::<dyn TokenStore>().await?.owned(user_id).await
        }

        /// The user's token with this ID, or `None` when the user has no such token, such as when
        /// it belongs to another user.
        ///
        /// # Errors
        ///
        /// Fails when the token can't be read, or as [`create`](Self::create) does.
        pub async fn find<U: Authenticatable>(user: &U, id: i64) -> Result<Option<Self>> {
            let user_id = owner(user).await?;
            crate::resolve::<dyn TokenStore>().await?.find(user_id, id).await
        }

        /// Delete the token, so it stops authenticating requests.
        ///
        /// # Errors
        ///
        /// Fails when the token can't be deleted.
        pub async fn revoke(&self) -> Result<()> {
            crate::resolve::<dyn TokenStore>().await?.revoke(self.id).await
        }

        /// Delete every token of the user, and return how many there were.
        ///
        /// # Errors
        ///
        /// Fails when the tokens can't be deleted, or as [`create`](Self::create) does.
        pub async fn revoke_all<U: Authenticatable>(user: &U) -> Result<u64> {
            let user_id = owner(user).await?;
            crate::resolve::<dyn TokenStore>().await?.revoke_all(user_id).await
        }
    }

    /// A token to create, from [`PersonalAccessToken::create`]. Await it to store the token.
    #[must_use = "a token is created only when awaited"]
    pub struct PendingAccessToken<'a, U> {
        user: &'a U,
        name: String,
        scopes: Scopes,
        expires_in: Option<ZonedDateTimeArithmetic>,
    }

    impl<U> fmt::Debug for PendingAccessToken<'_, U> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("PendingAccessToken")
                .field("name", &self.name)
                .field("scopes", &self.scopes)
                .finish_non_exhaustive()
        }
    }

    impl<U> PendingAccessToken<'_, U> {
        /// Give the token only these scopes, such as `["orders:read"]`. `["*"]` gives it every
        /// scope, as leaving this out does.
        pub fn scopes<I>(mut self, scopes: I) -> Self
        where
            I: IntoIterator,
            I::Item: AsRef<str>,
        {
            self.scopes = names(scopes).collect();
            self
        }

        /// Make the token stop working after `span`, such as `30.days()`. Without it, the token
        /// works until it's revoked.
        pub fn expires_in(mut self, span: impl Into<ZonedDateTimeArithmetic>) -> Self {
            self.expires_in = Some(span.into());
            self
        }
    }

    impl<'a, U: Authenticatable> IntoFuture for PendingAccessToken<'a, U> {
        type Output = Result<NewAccessToken>;
        type IntoFuture = BoxFuture<'a, Result<NewAccessToken>>;

        fn into_future(self) -> Self::IntoFuture {
            Box::pin(self.store())
        }
    }

    impl<U: Authenticatable> PendingAccessToken<'_, U> {
        async fn store(self) -> Result<NewAccessToken> {
            let registry = crate::resolve::<Registry>().await?;
            let config = registry.tokens::<U>()?;
            let now = crate::now();
            let expires_at = self
                .expires_in
                .map(|span| now.checked_add(span).map(|at| at.timestamp()))
                .transpose()
                .map_err(|error| crate::error::fail(format!("the token's expiry is out of range: {error}")))?;
            let user_id = serde_json::to_value(self.user.auth_id())?;

            let entropy = try_random(ENTROPY)?;
            let token = crate::resolve::<dyn TokenStore>()
                .await?
                .insert(TokenInsert {
                    user_id,
                    name: self.name,
                    hash: hash(&config.prefix, &entropy),
                    scopes: self.scopes,
                    expires_at,
                    created_at: now.timestamp(),
                })
                .await?;

            Ok(NewAccessToken {
                plain_text: plain_text(&config.prefix, token.id, &entropy),
                token,
            })
        }
    }

    /// The token a client sends: the prefix, the ID in base62, the random letters and digits, and
    /// the CRC-32 of the ID and those letters in hex, which lets secret scanners rule out random
    /// strings that start with the prefix.
    fn plain_text(prefix: &str, id: i64, entropy: &str) -> String {
        let mut digits = [b'0'; ID_LENGTH];
        let mut rest = scramble(u64::try_from(id).expect("the database gives tokens positive IDs"));
        for digit in digits.iter_mut().rev() {
            *digit = BASE62[usize::try_from(rest % 62).expect("a base62 digit fits in a usize")];
            rest /= 62;
        }
        let body = format!("{}{entropy}", String::from_utf8_lossy(&digits));

        format!("{prefix}{body}{:08x}", crc32fast::hash(body.as_bytes()))
    }

    /// Validate the checksum before querying the database. Read from the end so a change of prefix
    /// doesn't break existing tokens, and include the original prefix in the stored digest.
    pub struct Bearer {
        id: i64,
        hash: String,
    }

    impl Bearer {
        pub fn parse(value: &str) -> Option<Self> {
            let start = value.len().checked_sub(ID_LENGTH + ENTROPY + CHECKSUM)?;
            let (prefix, token) = value.split_at_checked(start)?;
            if !token.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                return None;
            }
            let (body, checksum) = token.split_at(ID_LENGTH + ENTROPY);
            if checksum != format!("{:08x}", crc32fast::hash(body.as_bytes())) {
                return None;
            }
            let (digits, entropy) = body.split_at(ID_LENGTH);
            let scrambled = digits.bytes().try_fold(0_u64, |id, digit| {
                let value = BASE62.iter().position(|candidate| *candidate == digit)?;
                id.checked_mul(62)?.checked_add(u64::try_from(value).ok()?)
            })?;
            let id = i64::try_from(unscramble(scrambled)).ok()?;
            (id > 0).then(|| Self {
                id,
                hash: hash(prefix, entropy),
            })
        }
    }

    fn hash(prefix: &str, entropy: &str) -> String {
        hex::encode(Sha256::new().chain_update(prefix).chain_update(entropy).finalize())
    }

    /// Spread token IDs over every `u64`, so that a token's ID digits look as random as the rest of
    /// it, with MurmurHash3's 64-bit finalizer. It hides the ID only from a glance: anyone may run
    /// [`unscramble`].
    const fn scramble(mut id: u64) -> u64 {
        id ^= id >> 33;
        id = id.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        id ^= id >> 33;
        id = id.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        id ^ (id >> 33)
    }

    /// The ID that [`scramble`] turned into `scrambled`. Each step undoes one of its steps, in
    /// reverse: a shift of 33 or more undoes itself, and each multiplier has an inverse modulo 2⁶⁴.
    const fn unscramble(mut scrambled: u64) -> u64 {
        scrambled ^= scrambled >> 33;
        scrambled = scrambled.wrapping_mul(0x9CB4_B2F8_1293_37DB);
        scrambled ^= scrambled >> 33;
        scrambled = scrambled.wrapping_mul(0x4F74_430C_22A5_4005);
        scrambled ^ (scrambled >> 33)
    }

    pub async fn authenticate<U: Authenticatable>(
        provider: &dyn Provider<U>,
        bearer: &Bearer,
    ) -> Result<Option<(U, PersonalAccessToken)>> {
        let store = crate::resolve::<dyn TokenStore>().await?;
        let Some(Credential {
            user_id,
            hash,
            mut token,
        }) = store.lookup(bearer.id).await?
        else {
            return Ok(None);
        };
        let now = crate::now().timestamp();
        if !bool::from(bearer.hash.as_bytes().ct_eq(hash.as_bytes())) || token.expires_at.is_some_and(|at| at <= now) {
            return Ok(None);
        }

        let user_id = serde_json::from_value::<U::Id>(user_id).map_err(|error| {
            crate::error::fail(format!(
                "the `user_id` of personal access token {} isn't a `{}`: give the column the type of your users' \
             IDs ({error})",
                token.id,
                std::any::type_name::<U::Id>()
            ))
        })?;
        let Some(user) = provider.find(&user_id).await? else {
            return Ok(None);
        };

        if token.last_used_at.is_none_or(|used| used + LAST_USED_RESOLUTION <= now) {
            match store.touch(token.id, now).await {
                Ok(_) => token.last_used_at = Some(now),
                Err(error) => crate::report(error),
            }
        }

        Ok(Some((user, token)))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_public_format_round_trips_bigint_ids_and_rejects_corruption() {
            let entropy = "a".repeat(ENTROPY);
            for id in [1, 61, 62, i64::MAX] {
                let token = plain_text("acme_", id, &entropy);
                assert_eq!(Bearer::parse(&token).unwrap().id, id);
                assert!(Bearer::parse(&token.replacen(&entropy, &"b".repeat(ENTROPY), 1)).is_none());
            }
            assert!(plain_text("acme_", 1, &entropy).starts_with("acme_FTwEii7YqQm"));
        }
    }
}
