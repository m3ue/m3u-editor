use laravel::model::model;

/// The editor's `arr_integrations` table: a user's Radarr or Sonarr server.
#[model]
pub struct ArrIntegration {
    pub id: i64,
    pub name: Option<String>,
    pub r#type: Option<String>,
    pub user_id: Option<i64>,
    pub enabled: Option<bool>,
    pub guest_enabled: Option<bool>,
    pub url: Option<String>,
    /// Encrypted (the editor's `encrypted` cast).
    pub api_key: Option<String>,
    pub quality_profile_id: Option<i32>,
    pub root_folder_path: Option<String>,
}

impl ArrIntegration {
    pub fn is_radarr(&self) -> bool {
        self.r#type.as_deref() == Some("radarr")
    }
}
