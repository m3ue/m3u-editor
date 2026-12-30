use super::Session;
use super::SessionInternals as _;
use crate::context::{Context, Internals};
use crate::http::Redirect;

impl Redirect {
    /// Redirect back to the previous page. That's the request's `Referer` when it's on the
    /// application's origin, or else the last page the session saw, or else the application's URL.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn back() -> Self {
        Self::to(previous_url(&Context::expect("Redirect::back()")))
    }
}

pub(crate) fn previous_url(context: &Context) -> String {
    same_origin_referer(context)
        .or_else(|| Session::of(context)?.previous_url())
        .unwrap_or_else(|| format!("{}/", context.origin()))
}

pub(crate) fn same_origin_referer(context: &Context) -> Option<String> {
    context
        .request()
        .and_then(|request| request.referer())
        .filter(|referer| is_same_origin(referer, context.origin()))
}

fn is_same_origin(url: &str, origin: &str) -> bool {
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    origin.join(url).is_ok_and(|url| url.origin() == origin.origin())
}
