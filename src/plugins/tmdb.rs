//! TMDB lookups with the editor's own key (`ctx.tmdb`): the key stays here, and the requests
//! count against the rate limit the editor's own share.

use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::{Value, json};

use super::host::{Answer, Host};
use crate::media::on_demand::tmdb_config;
use crate::media::tmdb::client::{BASE_URL, Config, wait_for_rate_limit};
use crate::support::settings::GeneralSettings;

/// Parameters that sign a request in, which only the editor's key does.
const RESERVED: &[&str] = &[
    "api_key",
    "access_token",
    "session_id",
    "guest_session_id",
    "request_token",
];

async fn config() -> Result<Option<Config>, String> {
    let settings = GeneralSettings::load().await.map_err(|error| error.to_string())?;
    Ok(tmdb_config(&settings))
}

/// A path of TMDB's read API, never an account's or a sign-in's.
fn valid_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|rest| {
        let mut segments = rest.split('/');
        let plain = segments.clone().all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        });
        plain && !matches!(segments.next(), Some("account" | "authentication" | "guest_session"))
    })
}

impl Host {
    /// Whether TMDB is set up, and the language Settings picks for it.
    pub(super) async fn tmdb_info(&self) -> Answer {
        let config = config().await?;
        Ok(json!({
            "configured": config.is_some(),
            "language": config.map(|config| config.language),
        }))
    }

    pub(super) async fn tmdb_get(&self, args: &Value) -> Answer {
        let path = args["path"].as_str().unwrap_or_default();
        if !valid_path(path) {
            return Err(format!(
                "tmdb.get can't request [{path}]. Use a path such as /search/movie."
            ));
        }
        let Some(config) = config().await? else {
            return Err("TMDB isn't set up. Add an API key in Settings > Integrations.".to_owned());
        };
        let mut query = vec![("api_key".to_owned(), config.api_key.clone())];
        let given = args
            .get("query")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if !given.contains_key("language") {
            query.push(("language".to_owned(), config.language.clone()));
        }
        for (name, value) in given {
            if RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
                return Err(format!("tmdb.get can't set [{name}]."));
            }
            let value = match value {
                Value::Null => continue,
                Value::String(text) => text,
                Value::Number(number) => number.to_string(),
                Value::Bool(flag) => flag.to_string(),
                _ => return Err(format!("tmdb.get takes [{name}] as text, a number or a boolean.")),
            };
            query.push((name, value));
        }
        wait_for_rate_limit(config.rate_limit).await;
        let base = config.base_url.as_deref().unwrap_or(BASE_URL);
        // The error isn't passed on: it names the URL, which holds the key
        let response = client::get(format!("{base}{path}"))
            .query(query)
            .timeout(15.seconds())
            .send()
            .await
            .map_err(|_| "TMDB couldn't be reached.".to_owned())?;
        Ok(json!({
            "status": response.status().as_u16(),
            "ok": response.successful(),
            "data": serde_json::from_slice::<Value>(response.bytes()).unwrap_or(Value::Null),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::valid_path;

    #[test]
    fn only_tmdbs_read_paths_are_requested() {
        assert!(valid_path("/search/movie"));
        assert!(valid_path("/tv/1399/season/1/episode/2"));
        for path in [
            "",
            "/",
            "search/movie",
            "/../4/account",
            "/movie/1?api_key=x",
            "//evil.test",
            "/account",
            "/authentication/token/new",
        ] {
            assert!(!valid_path(path), "{path}");
        }
    }
}
