use std::collections::HashMap;

use http::StatusCode;

use super::Head;
use crate::http::IntoStatusCode;

/// The application's head layers, configured with
/// [`ApplicationBuilder::with_head`](crate::foundation::ApplicationBuilder::with_head) and a
/// package's [`Registrar::head`](crate::container::Registrar::head).
///
/// Each call merges into what earlier calls set, so packages set defaults first and the
/// application's settings win.
#[derive(Debug)]
pub struct HeadConfig {
    pub(super) defaults: Head,
    errors: Head,
    statuses: HashMap<StatusCode, Head>,
    inertia_prop: String,
}

impl Default for HeadConfig {
    fn default() -> Self {
        Self {
            defaults: Head::new(),
            errors: Head::new(),
            statuses: HashMap::new(),
            inertia_prop: "head".to_owned(),
        }
    }
}

impl HeadConfig {
    /// Merges `head` into the defaults, the lowest layer, which applies to every route and page.
    ///
    /// The defaults' title renders as written. A title from any other layer renders through the
    /// [title template](Head::title_template). The defaults' Open Graph images, videos, and audio
    /// files show only on pages with none of that kind of their own.
    pub fn defaults(&mut self, head: Head) -> &mut Self {
        self.defaults = std::mem::take(&mut self.defaults).overlay(head);
        self
    }

    /// Merges `head` into the metadata of every error page. Error metadata takes precedence over
    /// route and page metadata.
    pub fn errors(&mut self, head: Head) -> &mut Self {
        self.errors = std::mem::take(&mut self.errors).overlay(head);
        self
    }

    /// Merges `head` into the metadata of one error status, given as a number or a
    /// [`StatusCode`]. This metadata takes precedence over [`errors`](Self::errors).
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn error(&mut self, status: impl IntoStatusCode, head: Head) -> &mut Self {
        let status = status.into_status_code();
        let layer = self.statuses.remove(&status).unwrap_or_default().overlay(head);
        self.statuses.insert(status, layer);
        self
    }

    /// Sets the name of the Inertia prop that carries the head. The default is `head`. Pass the
    /// same name to the client's `serverHead` option, such as `head.inertia_prop("_head")` with
    /// `serverHead: '_head'`.
    ///
    /// A page or shared prop with this name fails the request with a `500`, because the client
    /// adds the prop's strings to the document head as HTML.
    pub fn inertia_prop(&mut self, name: impl Into<String>) -> &mut Self {
        self.inertia_prop = name.into();
        self
    }

    /// An error page's layer. It starts with the status reason as the title, then merges the
    /// metadata for every error, then the metadata for this status.
    pub(crate) fn error_layer(&self, status: StatusCode) -> Head {
        let layer = Head::new()
            .title(crate::error::reason(status))
            .overlay(self.errors.clone());

        match self.statuses.get(&status) {
            Some(head) => layer.overlay(head.clone()),
            None => layer,
        }
    }
}

/// What Laravel's own crates read from a [`HeadConfig`].
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait HeadConfigInternals {
    /// The name of the Inertia prop that carries the head.
    fn inertia_prop_name(&self) -> &str;
}

impl HeadConfigInternals for HeadConfig {
    fn inertia_prop_name(&self) -> &str {
        &self.inertia_prop
    }
}
