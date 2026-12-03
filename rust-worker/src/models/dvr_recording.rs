use laravel::model::model;

/// The editor's `dvr_recordings` table, limited to the columns the worker reads.
#[model]
pub struct DvrRecording {
    pub id: i64,
    pub title: Option<String>,
}
