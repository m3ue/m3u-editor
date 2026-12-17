use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value};

use super::{Engine, ViewError, ViewFile, ViewFinder, ViewSource};
use crate::config::Config;

/// Configures views: engines, namespaces, shared data, and the `MiniJinja` environment. A service
/// provider receives it through its registrar, and an application receives it in
/// [`with_views`](crate::foundation::ApplicationBuilder::with_views).
///
/// ```
/// use laravel::config::Config;
/// use laravel::view::ViewConfig;
///
/// fn views(views: &mut ViewConfig, config: &Config) {
///     views
///         .share("support_email", config.mail.from.email())
///         .namespace("billing", "vendor/billing/resources/views");
/// }
/// ```
pub struct ViewConfig {
    engines: Vec<(String, Arc<dyn Engine>)>,
    namespaces: BTreeMap<String, ViewSource>,
    shared: Map<String, Value>,
    base_path: PathBuf,
    #[cfg(feature = "minijinja")]
    minijinja: Vec<super::jinja::Configure>,
}

impl ViewConfig {
    /// Renders views with this extension, such as `"twig"`, through `engine`, replacing any
    /// engine for it. A leading dot is ignored. For a view whose name has no extension, the
    /// finder tries the most recently registered engine's extension first.
    pub fn engine(&mut self, extension: &str, engine: impl Engine) -> &mut Self {
        let extension = extension.trim_start_matches('.').to_owned();
        self.engines.retain(|(existing, _)| *existing != extension);
        self.engines.insert(0, (extension, Arc::new(engine)));
        self
    }

    /// Finds views named `namespace::name` in a directory, or in files embedded with
    /// [`embed!`](crate::embed!), replacing any source for the namespace. A relative directory
    /// resolves against the application's base path.
    ///
    /// ```
    /// # use laravel::view::ViewConfig;
    /// fn views(views: &mut ViewConfig) {
    ///     // `mail::receipt` is `resources/mail/receipt.html`...
    ///     views.namespace("mail", "resources/mail");
    /// }
    /// ```
    ///
    /// A package embeds its views so that a deployed binary includes them, as in
    /// `views.namespace("billing", laravel::embed!("resources/views"))`.
    pub fn namespace(&mut self, namespace: &str, source: impl Into<ViewSource>) -> &mut Self {
        let source = match source.into() {
            ViewSource::Directory(directory) if directory.is_relative() => {
                ViewSource::Directory(self.base_path.join(directory))
            }
            source => source,
        };
        self.namespaces.insert(namespace.to_owned(), source);
        self
    }

    /// Shares a value with every view the application renders, under `key`. A view's own data
    /// replaces the shared value when the names match.
    ///
    /// To share data with the views of one request, such as the signed-in user, call
    /// [`view::share`](super::share) from a middleware instead.
    ///
    /// # Panics
    ///
    /// Panics when the value can't be serialized as JSON, such as a map whose keys aren't
    /// strings.
    #[track_caller]
    pub fn share(&mut self, key: &str, value: impl Serialize) -> &mut Self {
        let value = match serde_json::to_value(value) {
            Ok(value) => value,
            Err(error) => panic!("the shared view data `{key}` can't be serialized: {error}"),
        };
        self.shared.insert(key.to_owned(), value);
        self
    }

    /// Configures the built-in `MiniJinja` environment, such as to add filters and functions of
    /// your own.
    ///
    /// Each call adds to the environment, whichever extensions the engine is registered for. A
    /// package's provider and the application can each configure the environment without
    /// replacing the other's configuration. The application's `with_views` runs last.
    ///
    /// ```
    /// use laravel::view::ViewConfig;
    ///
    /// fn views(views: &mut ViewConfig) {
    ///     views.minijinja(|environment| {
    ///         environment.add_filter("money", |cents: i64| format!("${}.{:02}", cents / 100, cents % 100));
    ///         environment.add_function("year", || laravel::now().year());
    ///     });
    /// }
    /// ```
    #[cfg(feature = "minijinja")]
    pub fn minijinja(
        &mut self,
        configure: impl Fn(&mut minijinja::Environment<'static>) + Send + Sync + 'static,
    ) -> &mut Self {
        self.minijinja.push(Arc::new(configure));
        self
    }
}

/// What Laravel's own crates do with a [`ViewConfig`].
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait ViewConfigInternals {
    /// An empty configuration, whose relative namespace directories resolve against the
    /// application's base path.
    fn new(config: &Config) -> Self;

    /// The application's views, as configured.
    fn build(self, config: &Config) -> Views;
}

impl ViewConfigInternals for ViewConfig {
    fn new(config: &Config) -> Self {
        Self {
            engines: Vec::new(),
            namespaces: BTreeMap::new(),
            shared: Map::new(),
            base_path: config.app.base_path.clone(),
            #[cfg(feature = "minijinja")]
            minijinja: Vec::new(),
        }
    }

    fn build(self, config: &Config) -> Views {
        let extensions = self.engines.iter().map(|(extension, _)| extension.clone()).collect();
        let finder = ViewFinder::new(
            config.app.resource_path("views"),
            self.namespaces,
            extensions,
            config.app.debug,
        );

        Views {
            engines: self.engines,
            finder: Arc::new(finder),
            shared: self.shared,
            #[cfg(feature = "minijinja")]
            minijinja: self.minijinja.into(),
        }
    }
}

impl fmt::Debug for ViewConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewConfig")
            .field(
                "extensions",
                &self.engines.iter().map(|(extension, _)| extension).collect::<Vec<_>>(),
            )
            .field("namespaces", &self.namespaces)
            .field("shared", &self.shared.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// An application's views, as configured.
pub struct Views {
    engines: Vec<(String, Arc<dyn Engine>)>,
    pub(super) finder: Arc<ViewFinder>,
    pub(super) shared: Map<String, Value>,
    #[cfg(feature = "minijinja")]
    pub(super) minijinja: Box<[super::jinja::Configure]>,
}

impl Views {
    /// Finds a view's file and the engine for its extension.
    pub(crate) fn find(&self, name: &str) -> Result<(Arc<ViewFile>, &dyn Engine), ViewError> {
        if self.engines.is_empty() {
            return Err(ViewError::NoEngines { name: name.to_owned() });
        }

        let file = self.finder.find(name)?;
        let (_, engine) = self
            .engines
            .iter()
            .find(|(extension, _)| *extension == file.extension)
            .expect("the finder only finds files with an engine's extension");

        Ok((file, &**engine))
    }
}

impl fmt::Debug for Views {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Views")
            .field("finder", &self.finder)
            .field("shared", &self.shared.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}
