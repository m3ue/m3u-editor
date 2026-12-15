use std::fmt;

use serde::Serialize;

use super::{IntoResponse, Response};

/// HTML markup that a response sends as `text/html`. It holds either a rendered
/// [`View`](crate::view::View) or markup of your own from [`Html::raw`].
///
/// In a view's data, `Html` serializes as a plain string, so the template escapes it unless the
/// template marks it safe, as `MiniJinja`'s `|safe` filter does. To pass markup to a view
/// unescaped, use [`View::with_html`](crate::view::View::with_html).
#[must_use = "rendered markup does nothing unless it's sent or used"]
#[derive(Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Html(String);

impl Html {
    /// Wrap markup to send as it is, without escaping. Use it only for markup you trust, because
    /// untrusted markup could inject scripts into the page.
    pub fn raw(markup: impl Into<String>) -> Self {
        Self(markup.into())
    }

    /// The markup.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The markup, as a `String`.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Html").field(&self.0).finish()
    }
}

impl From<Html> for String {
    fn from(html: Html) -> Self {
        html.0
    }
}

impl IntoResponse for Html {
    fn into_response(self) -> Response {
        axum::response::Html(self.0).into_response()
    }
}
