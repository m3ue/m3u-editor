//! A Dynamic Group's create and edit form (`DynamicGroupRuleActions`): the playlist, then the
//! Playlist form's rule fields with the listing's content type. Saving writes the rule into the
//! playlist's `dynamic_groups_config` (appended, or replaced in place), makes or renames its row
//! now and queues the refresh that fetches its members from TMDB.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel_http::validation::ValidAll;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use super::{Kind, config, find, rule_index};
use crate::http::handlers::ui::playlists::sources::{self, dynamic_groups as rules};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Field, Form, FormSection, FormTab, Method, toast};
use crate::models::{DynamicGroup, Playlist, User};
use crate::support::lang;

/// A group's form page.
#[derive(Page)]
#[page("dynamic-groups/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// What the create page is opened with: the listing's playlist tab.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct CreateQuery {
    playlist: Option<i64>,
}

fn title(kind: Kind, editing: bool) -> String {
    lang::get(match (kind, editing) {
        (Kind::Vod, false) => "Create VOD Dynamic Group",
        (Kind::Series, false) => "Create Series Dynamic Group",
        (Kind::Vod, true) => "Edit VOD Dynamic Group",
        (Kind::Series, true) => "Edit Series Dynamic Group",
    })
}

/// `schema()`: the playlist picker (locked on edit), the type held, and the rule's fields
/// without its Content Type.
async fn form(user: &User, kind: Kind, group: Option<(&DynamicGroup, &Playlist)>) -> laravel::Result<Vec<Field>> {
    let (playlist_field, lookups) = match group {
        Some((_, playlist)) => (
            Field::select(
                "playlist_id",
                "Playlist",
                [(playlist.id.to_string(), playlist.name.clone())],
            )
            .disabled(true),
            playlist.clone(),
        ),
        None => {
            let playlists: Vec<(String, String)> = Playlist::query()
                .filter(Playlist::user_id.eq(user.id))
                .order_by(Playlist::name.asc())
                .get()
                .await?
                .into_iter()
                .map(|playlist| (playlist.id.to_string(), playlist.name))
                .collect();
            (
                Field::select("playlist_id", "Playlist", playlists).help(
                    "The Dynamic Group rule will be appended to this source's Dynamic Groups (TMDB) configuration.",
                ),
                sources::new_source(user).await?,
            )
        }
    };
    let mut fields = vec![
        playlist_field.column_span_full(),
        Field::hidden("type", json!(kind.r#type())),
    ];
    fields.extend(
        rules::rule_fields(&lookups)
            .await?
            .into_iter()
            .filter(|field| field.name != "type"),
    );
    Ok(fields)
}

fn page(kind: Kind, fields: Vec<Field>, values: BTreeMap<String, Value>, group: Option<&DynamicGroup>) -> Edit {
    let (url, method, submit, actions) = match group {
        Some(group) => (
            format!("/dynamic-groups/{}", group.id),
            Method::Put,
            "Save changes",
            vec![
                Action::delete("delete", "Delete", format!("/dynamic-groups/{}?from=view", group.id)).confirm(
                    "Delete",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            ],
        ),
        None => (kind.path().to_owned(), Method::Post, "Create", Vec::new()),
    };
    Edit {
        title: title(kind, group.is_some()),
        actions,
        form: Form {
            url,
            method,
            tabs: vec![FormTab {
                name: "rule".to_owned(),
                label: "Dynamic Group".to_owned(),
                icon: None,
                sections: vec![FormSection::new(None, fields).columns(12)],
            }],
            values,
            submit_label: submit.to_owned(),
        }
        .rules_from::<rules::DynamicGroupRule>()
        .rules_from::<NewGroup>(),
    }
}

async fn create(kind: Kind, user: &User, query: CreateQuery) -> laravel::Result<laravel::inertia::Page> {
    laravel::abort_if(!super::available().await?, 404)?;
    let mut values = rules::new_rule();
    values.insert("type".to_owned(), json!(kind.r#type()));
    values.insert("playlist_id".to_owned(), json!(query.playlist.map(|id| id.to_string())));
    let fields = form(user, kind, None).await?;
    Ok(page(kind, fields, values, None).render())
}

pub async fn create_vod(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<CreateQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    create(Kind::Vod, &user, query).await
}

pub async fn create_series(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<CreateQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    create(Kind::Series, &user, query).await
}

/// The edit page, while the group's rule is still in its playlist's config.
pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let group = find(&user, id).await?;
    let playlist = Playlist::query().find(group.playlist_id).await?.or_abort(404)?;
    let config = config(playlist.id).await?;
    let index = rule_index(&group, &config).or_abort(404)?;
    let kind = Kind::of(&group.kind);
    let mut values: BTreeMap<String, Value> = rules::card(&config[index]).into_iter().collect();
    values.insert("playlist_id".to_owned(), json!(playlist.id.to_string()));
    values.insert("type".to_owned(), json!(group.kind));
    let fields = form(&user, kind, Some((&group, &playlist))).await?;
    Ok(page(kind, fields, values, Some(&group)).render())
}

/// `fail()`: the save refused, said in a toast.
fn fail(body: &str) -> laravel::Result<Redirect> {
    toast("error", "Dynamic Group not saved", Some(body))?;
    Ok(Redirect::back())
}

/// `save()`: the rule checked, written into the playlist's config and materialized, its members
/// refreshed in a while. The group's id, or the refusal.
async fn save(
    playlist: &Playlist,
    kind: Kind,
    rule: rules::DynamicGroupRule,
    group: Option<&DynamicGroup>,
) -> laravel::Result<Result<i64, Redirect>> {
    let rule = rule.of_type(kind.r#type());
    rules::check_at(std::slice::from_ref(&rule), |_, field| field.to_owned())?;
    let Value::Array(mut stored) = rules::stored(std::slice::from_ref(&rule)).await? else {
        unreachable!("a list of rules")
    };
    let Some(Value::Object(mut stored)) = stored.pop() else {
        unreachable!("one rule")
    };
    let name = stored
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    stored.insert("name".to_owned(), json!(name));

    let mut config: Vec<Map<String, Value>> = config(playlist.id).await?;
    let index = match group {
        Some(group) => match rule_index(group, &config) {
            Some(index) => Some(index),
            None => {
                return Ok(Err(fail(&lang::get(
                    "This group's rule is no longer in the source's Dynamic Groups (TMDB) configuration.",
                ))?));
            }
        },
        None => None,
    };

    // A second rule with the same identity would map onto the same row; so would a row whose
    // rule is gone but which still holds that identity
    let identity = crate::media::dynamic_groups::identity(&stored);
    let duplicates_rule = config
        .iter()
        .enumerate()
        .any(|(at, existing)| Some(at) != index && crate::media::dynamic_groups::identity(existing) == identity);
    let duplicates_row = match group {
        Some(group) => {
            DynamicGroup::query()
                .filter(DynamicGroup::playlist_id.eq(playlist.id))
                .filter(DynamicGroup::kind.eq(identity.0.as_str()))
                .filter(DynamicGroup::source.eq(identity.1.as_str()))
                .filter(DynamicGroup::name.eq(identity.2.as_str()))
                .filter(DynamicGroup::id.ne(group.id))
                .count()
                .await?
                > 0
        }
        None => false,
    };
    if duplicates_rule || duplicates_row {
        return Ok(Err(fail(&lang::get(
            "This source already has a dynamic group with this name and source.",
        ))?));
    }

    let index = match index {
        Some(index) => {
            config[index] = stored.clone();
            index
        }
        None => {
            config.push(stored.clone());
            config.len() - 1
        }
    };
    let config: Vec<Value> = config.into_iter().map(Value::Object).collect();
    db::table("playlists")
        .filter(col("id").eq(playlist.id))
        .update(
            Values::new()
                .set("dynamic_groups_config", Value::Array(config))
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;

    // Renamed in place first, so the materialize finds the row by the rule's new identity and
    // its id (the Xtream category id, the cached downloads' links) stays
    if let Some(group) = group {
        DynamicGroup::query()
            .filter(DynamicGroup::id.eq(group.id))
            .update_values(
                Values::new()
                    .set("source", identity.1.clone())
                    .set("name", identity.2.clone()),
            )
            .await?;
    }
    let id = crate::media::dynamic_groups::materialize_rule(playlist, &stored, index as i64).await?;
    crate::media::dynamic_groups::queue_refresh(playlist.id).await?;
    match id {
        Some(id) => Ok(Ok(id)),
        None => Ok(Err(fail(&lang::get("Select a content type and source first."))?)),
    }
}

/// A new group's playlist, beside its rule (the Sources form's rules have none).
#[laravel::input]
#[validate(anyone)]
pub struct NewGroup {
    #[validate(required, label = "Playlist")]
    playlist_id: Option<String>,
}

async fn store(kind: Kind, user: &User, rule: rules::DynamicGroupRule) -> laravel::Result<Redirect> {
    laravel::abort_if(!super::available().await?, 404)?;
    let playlist = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .find(rule.playlist_id().unwrap_or_default())
        .await?
        .or_abort(404)?;
    match save(&playlist, kind, rule, None).await? {
        Ok(id) => {
            toast(
                "success",
                "Dynamic Group created",
                Some(&lang::get(
                    "Its members are being fetched from TMDB and will appear shortly.",
                )),
            )?;
            Ok(Redirect::to(format!("/dynamic-groups/{id}")))
        }
        Err(refused) => Ok(refused),
    }
}

pub async fn store_vod(
    Authenticated(user): Authenticated<User>,
    ValidAll((rule, _), _): ValidAll<(rules::DynamicGroupRule, NewGroup)>,
) -> laravel::Result<Redirect> {
    store(Kind::Vod, &user, rule).await
}

pub async fn store_series(
    Authenticated(user): Authenticated<User>,
    ValidAll((rule, _), _): ValidAll<(rules::DynamicGroupRule, NewGroup)>,
) -> laravel::Result<Redirect> {
    store(Kind::Series, &user, rule).await
}

/// Save the group's rule (its playlist and type stay), then on to its page.
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(rule): Valid<rules::DynamicGroupRule>,
) -> laravel::Result<Redirect> {
    let group = find(&user, id).await?;
    let playlist = Playlist::query().find(group.playlist_id).await?.or_abort(404)?;
    match save(&playlist, Kind::of(&group.kind), rule, Some(&group)).await? {
        Ok(_) => {
            toast("success", "Saved", None)?;
            Ok(Redirect::to(format!("/dynamic-groups/{}", group.id)))
        }
        Err(refused) => Ok(refused),
    }
}
