use std::sync::Arc;
use std::time::Duration;

use super::middleware::Backend;
use super::{Identity, SessionStore, Write};
use crate::container::Bindings;
use crate::error::Result;
use crate::redis::client::{ExistenceCheck, SetExpiry, SetOptions};
use crate::redis::{Commands, Connection, RedisManager, milliseconds};

struct RedisStore {
    redis: Arc<RedisManager>,
    connection: Option<String>,
    prefix: String,
}

pub(super) fn register(app: &mut Bindings) {
    let config = app.config();
    let (connection, prefix) = (config.session.connection.clone(), config.cache.prefix.clone());

    app.singleton(move |app| {
        let (connection, prefix) = (connection.clone(), prefix.clone());
        async move {
            let redis = app.resolve::<RedisManager>().await?;
            Ok(Backend::Store(Box::new(RedisStore {
                redis,
                connection,
                prefix,
            })))
        }
    });
}

impl RedisStore {
    fn connection(&self) -> Result<Connection> {
        match &self.connection {
            Some(name) => self.redis.connection(name),
            None => self.redis.default_connection(),
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}{id}", self.prefix)
    }
}

impl SessionStore for RedisStore {
    async fn read(&self, id: &str, _lifetime: Duration) -> Result<Option<String>> {
        Ok(self.connection()?.get(self.key(id)).await?)
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        _identity: &Identity,
        write: Write,
    ) -> Result<()> {
        let mut options = SetOptions::default().with_expiration(SetExpiry::PX(milliseconds(lifetime)));
        // Only rewrite a session that's still stored, so a request in flight during a logout can't store it again...
        if write == Write::Existing {
            options = options.conditional_set(ExistenceCheck::XX);
        }
        self.connection()?.set_options(self.key(id), payload, options).await?;

        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.connection()?.del(self.key(id)).await?;

        Ok(())
    }
}
