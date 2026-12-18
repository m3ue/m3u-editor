use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::middleware::Backend;
use super::{FileStore, MemoryStore, SessionStore};
use crate::config::session::Driver;
use crate::container::{Bindings, Container};
use crate::error::Result;

type Factory = Arc<dyn Fn(Container) -> BoxFuture<'static, Result<Backend>> + Send + Sync>;

/// The session drivers that `SESSION_DRIVER` selects from. You may add a store of your own here.
///
/// Only the selected driver's factory runs, when a request first uses the session. A later
/// registration under the same name replaces an earlier one, including a built-in driver.
///
/// ```
/// use laravel::{Application, session::MemoryStore};
///
/// Application::configure().with_services(|app| {
///     app.singleton(|_| async { Ok(MemoryStore::default()) });
///     app.sessions()
///         .extend("shared", |app| async move { app.resolve::<MemoryStore>().await });
/// });
/// ```
#[derive(Default)]
pub struct Drivers {
    factories: HashMap<String, Factory>,
}

impl fmt::Debug for Drivers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.factories.keys().collect();
        names.sort();
        f.debug_struct("Drivers").field("drivers", &names).finish()
    }
}

impl Drivers {
    /// Register a store factory under a case-insensitive driver name.
    ///
    /// The factory receives the container, with the final configuration, and may resolve
    /// services. When the factory fails, the request fails, and the next request calls the factory
    /// again.
    pub fn extend<S, F, Fut>(&mut self, name: &str, factory: F) -> &mut Self
    where
        S: SessionStore,
        F: Fn(Container) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<S>> + Send + 'static,
    {
        self.factories.insert(
            name.to_ascii_lowercase(),
            Arc::new(move |app| {
                let store = factory(app);
                Box::pin(async move { Ok(Backend::Store(Box::new(store.await?))) })
            }),
        );
        self
    }
}

/// Framework-only helpers on [`Drivers`].
pub trait DriversInternals {
    /// Register the configured driver's backend.
    ///
    /// The `database` driver isn't built in here, because the database crate builds beside this
    /// crate. `laravel-rust` adds the driver with [`Drivers::extend`] before the application's
    /// providers run.
    ///
    /// # Errors
    ///
    /// Fails when the configured session driver isn't registered or requires an enabled feature.
    fn register(self, app: &mut Bindings) -> Result<()>;
}

impl DriversInternals for Drivers {
    fn register(mut self, app: &mut Bindings) -> Result<()> {
        let config = app.config();
        let name = match &config.session.driver {
            Driver::File => "file",
            Driver::Database => "database",
            Driver::Redis => "redis",
            Driver::Cookie => "cookie",
            Driver::Memory => "memory",
            Driver::Custom(name) => name,
        };

        if let Some(factory) = self.factories.remove(&name.to_ascii_lowercase()) {
            app.singleton(move |app| factory(app));
            return Ok(());
        }

        match &config.session.driver {
            Driver::File => {
                let directory = config.app.base_path.join(&config.session.files);
                app.instance(Backend::Store(Box::new(FileStore::new(directory))));
            }
            Driver::Memory => {
                app.instance(Backend::Store(Box::new(MemoryStore::default())));
            }
            Driver::Cookie => {
                app.instance(Backend::Cookie);
            }
            Driver::Database => {
                return Err(crate::Error::msg(
                    "the `database` session driver needs a database driver feature: `database-sqlite`, \
                     `database-postgres` or `database-mysql`",
                ));
            }
            #[cfg(feature = "redis")]
            Driver::Redis => super::redis::register(app),
            #[cfg(not(feature = "redis"))]
            Driver::Redis => {
                return Err(crate::Error::msg(
                    "the `redis` session driver needs the `redis` feature",
                ));
            }
            Driver::Custom(name) if name == "array" => {
                return Err(crate::Error::msg(
                    "the session driver `array` isn't registered: the in-memory driver is `memory`",
                ));
            }
            Driver::Custom(name) => {
                return Err(crate::Error::msg(format!(
                    "the session driver `{name}` isn't registered"
                )));
            }
        }

        Ok(())
    }
}
