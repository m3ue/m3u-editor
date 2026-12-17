use laravel::model::{BelongsTo, HasMany, HasManyThrough, model};
use laravel::numeric::Decimal;
use laravel::time::Timestamp;

use crate::models::{Playlist, Series};

/// The editor's `categories` table, limited to the columns the worker reads or writes.
#[model(table = "categories")]
pub struct Category {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub name_internal: Option<String>,
    pub enabled: Option<bool>,
    pub stream_file_setting_id: Option<i64>,
    pub source_category_id: Option<i32>,
    pub import_batch_no: Option<String>,
    #[default]
    pub sort_order: Decimal,
    #[default]
    pub is_merged: bool,
    pub parent_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub playlist: BelongsTo<Option<Playlist>>,
    #[belongs_to(foreign_key = "parent_id")]
    pub parent: BelongsTo<Option<Category>>,
    /// The categories merged into this one (`children()`).
    #[has_many(foreign_key = "parent_id")]
    pub children: HasMany<Category>,
    #[has_many]
    pub series: HasMany<Series>,
    #[has_many(filter = Series::enabled.eq(true))]
    pub enabled_series: HasMany<Series>,
    /// A merged category's children's series (`descendantSeries()`).
    #[has_many_through(Category::children, Category::series)]
    pub descendant_series: HasManyThrough<Series>,
    #[has_many_through(Category::children, Category::enabled_series)]
    pub enabled_descendant_series: HasManyThrough<Series>,
}

owner_policy!(CategoryPolicy for Category);
