use serde::de::DeserializeOwned;

use super::Session;
use crate::error::Result;
use crate::http::Request;

impl Request {
    /// The request's session, available on routes in the `web` group:
    ///
    /// ```no_run
    /// use laravel::http::{Redirect, Request};
    ///
    /// async fn store(request: Request) -> laravel::Result<Redirect> {
    ///     request.session()?.flash("status", "Saved!");
    ///
    ///     Ok(Redirect::back())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with a `500` when the request has no session. Only routes in the `web` group have a
    /// session, which [`StartSession`](crate::session::StartSession) starts. Global middleware run
    /// before the session starts, so they don't see it either.
    pub fn session(&self) -> Result<&Session> {
        self.extension::<Session>().ok_or_else(super::missing)
    }

    /// The input flashed for this request by a previous form submission, by dot-notation path.
    /// Reading the input doesn't consume it. Returns `None` when the field was absent, its value
    /// isn't a `T`, or this request has no session.
    ///
    /// ```
    /// # fn form(request: laravel::http::Request) {
    /// let name: Option<String> = request.old("name");
    /// let tags = request.old::<Vec<String>>("tags").unwrap_or_default();
    /// # }
    /// ```
    pub fn old<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        self.extension::<Session>()?.old(path)
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use serde_json::{Map, Value};

    use super::*;

    #[test]
    fn old_input_reads_the_requests_session_without_context_or_consuming_values() {
        let mut request = Request::from_http(http::Request::get("/?name=Current").body(Body::empty()).unwrap());
        assert_eq!(request.old::<String>("name"), None);

        let session = Session::start("old-input-test".to_owned(), Map::new(), crate::session::Write::New).unwrap();
        request.extensions_mut().insert(session.clone());
        assert_eq!(request.old::<String>("name"), None);
        session.flash(
            "_old_input",
            serde_json::json!({
                "name": "Previous",
                "users": {"7": {"name": "Sparse"}},
                "tags": ["rust"],
                "blank": null,
            }),
        );

        assert_eq!(request.old("name"), Some("Previous".to_owned()));
        assert_eq!(request.old("name"), Some("Previous".to_owned()));
        assert_eq!(request.query_param("name").as_deref(), Some("Current"));
        assert_eq!(request.old("users.7.name"), Some("Sparse".to_owned()));
        assert_eq!(request.old("tags"), Some(vec!["rust".to_owned()]));
        assert_eq!(request.old::<u32>("name"), None);
        assert_eq!(request.old("blank"), Some(Value::Null));
        assert_eq!(request.old::<Value>("missing"), None);
    }
}
