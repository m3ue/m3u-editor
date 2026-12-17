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
    pub quality_profile_name: Option<String>,
    pub root_folder_path: Option<String>,
    /// The editor's wall clock.
    pub last_test_at: Option<laravel::time::civil::DateTime>,
    pub webhook_secret: Option<String>,
    /// "Use for caching".
    #[default]
    pub cache_enabled: bool,
    /// "Remove after leaving dynamic groups": auto-cached movies are tracked for cleanup.
    #[default]
    pub cache_cleanup: bool,
    /// "Fail back to the provider": arr cache requests are tracked for failback.
    #[default]
    pub cache_failback: bool,
    #[default]
    pub is_default_cache_target: bool,
}

impl ArrIntegration {
    pub fn is_radarr(&self) -> bool {
        self.r#type.as_deref() == Some("radarr")
    }

    pub fn is_sonarr(&self) -> bool {
        self.r#type.as_deref() == Some("sonarr")
    }
}
