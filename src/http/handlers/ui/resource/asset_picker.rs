//! The Upload and Browse Library buttons of a media URL field (`AssetPickerAction`): an image
//! uploaded into the asset library, or one picked from it, whose public URL fills the field.

use laravel::auth::Authenticated;
use laravel::http::UploadedFile;
use laravel::prelude::*;
use serde::Serialize;

use crate::media::assets;
use crate::models::{Asset, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// `assetOptions()`'s limit.
const LIMIT: u64 = 100;

#[laravel::query]
pub struct Search {
    search: Option<String>,
}

/// A library image, as Browse Library lists it: the URL the field takes, and its thumbnail's
/// on the page's own host (which `APP_URL` may not name as the browser reaches it).
#[derive(Serialize)]
pub struct PickedAsset {
    name: String,
    url: String,
    thumbnail: String,
}

/// `assetOptions()`: the library's public images, by name, those whose name has the search.
pub async fn search(
    _user: Authenticated<User>,
    Query(query): Query<Search>,
) -> laravel::Result<Json<Vec<PickedAsset>>> {
    let mut builder = Asset::query()
        .filter(Asset::is_image.eq(true) & Asset::disk.eq("public"))
        .order_by(Asset::name.asc())
        .limit(LIMIT);
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
    {
        builder = builder.filter(Asset::name.contains(search));
    }
    let found = builder.get().await?;
    let settings = GeneralSettings::load().await?;
    Ok(Json(
        found
            .into_iter()
            .map(|asset| PickedAsset {
                url: assets::public_url(&settings, &asset.path),
                thumbnail: format!("/storage/{}", asset.path.trim_start_matches('/')),
                name: asset.name,
            })
            .collect(),
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct Upload {
    #[validate(
        required,
        mimes("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        extensions("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        label = "Logo image"
    )]
    logo_file: Option<UploadedFile>,
}

/// Upload's answer: the stored image's public URL, for the field.
#[derive(Serialize)]
pub struct Uploaded {
    url: String,
}

/// Upload: the image stored in the library under a name of its own, and indexed.
pub async fn upload(_user: Authenticated<User>, Valid(input): Valid<Upload>) -> laravel::Result<Json<Uploaded>> {
    let Some(file) = input.logo_file else {
        laravel::validation::invalid!(logo_file => lang::trans("The :attribute field is required.", &[("attribute", &lang::get("Logo image"))]));
    };
    let path = file.store(assets::UPLOAD_DIRECTORY).disk("public").await?;
    let settings = GeneralSettings::load().await?;
    assets::index_file("public", &path, "upload", &settings.timezone()).await?;
    Ok(Json(Uploaded {
        url: assets::public_url(&settings, &path),
    }))
}
