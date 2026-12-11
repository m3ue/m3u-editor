use laravel::model::model;

/// An AED (Advanced EPG Dummy) profile, as the forms that pick one read it. The extraction
/// reads its other columns (`epg::aed`).
#[model]
pub struct AedProfile {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
}

impl AedProfile {
    /// The user's profiles as select options, by name.
    pub async fn choices(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
        Ok(Self::query()
            .filter(Self::user_id.eq(user_id))
            .order_by(Self::name.asc())
            .get()
            .await?
            .into_iter()
            .map(|profile| (profile.id.to_string(), profile.name))
            .collect())
    }

    /// Whether the profile is the user's.
    pub async fn owned_by(id: i64, user_id: i64) -> laravel::Result<bool> {
        Ok(Self::query()
            .filter(Self::id.eq(id) & Self::user_id.eq(user_id))
            .count()
            .await?
            > 0)
    }
}
