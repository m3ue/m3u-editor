use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `series` table, limited to the columns the worker reads or writes.
#[model(table = "series")]
pub struct Series {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub category_id: Option<i64>,
    pub source_category_id: Option<i32>,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub is_custom: Option<bool>,
    pub aio_integration_id: Option<i64>,
    pub aio_match_profile_id: Option<i64>,
    pub aio_item_id: Option<String>,
    pub aio_type: Option<String>,
    pub source_series_id: Option<i64>,
    pub import_batch_no: Option<String>,
    pub new: Option<bool>,
    pub plot: Option<String>,
    pub cover: Option<String>,
    pub genre: Option<String>,
    pub release_date: Option<String>,
    pub rating: Option<String>,
    pub rating_5based: Option<f64>,
    pub cast: Option<String>,
    pub director: Option<String>,
    pub youtube_trailer: Option<String>,
    pub backdrop_path: Option<Value>,
    pub metadata: Option<Value>,
    /// Text in the table; the editor casts `tmdb_id` and `tvdb_id` to integers.
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub sync_location: Option<String>,
    pub sync_settings: Option<Value>,
    pub stream_file_setting_id: Option<i64>,
    pub last_metadata_fetch: Option<Timestamp>,
    pub last_modified: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(SeriesPolicy for Series);

impl Series {
    /// `getMovieDbIds()`: `(tmdb, tvdb, imdb)`, each the column, then the metadata's; TMDB
    /// as an int, the others as they are.
    pub fn movie_db_ids(&self) -> (Option<i64>, Option<Value>, Option<Value>) {
        let lookup = |key: &str| {
            self.metadata
                .as_ref()
                .and_then(|metadata| metadata.get(key))
                .filter(|value| !value.is_null())
                .cloned()
        };
        let column = |value: &Option<String>| value.clone().map(Value::String);
        let tmdb = column(&self.tmdb_id)
            .or_else(|| lookup("tmdb_id"))
            .or_else(|| lookup("tmdb"))
            .map(|id| crate::support::json::int(&id));
        let tvdb = column(&self.tvdb_id)
            .or_else(|| lookup("tvdb_id"))
            .or_else(|| lookup("tvdb"));
        let imdb = column(&self.imdb_id)
            .or_else(|| lookup("imdb_id"))
            .or_else(|| lookup("imdb"));
        (tmdb, tvdb, imdb)
    }
}
