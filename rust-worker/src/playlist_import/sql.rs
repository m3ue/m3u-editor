//! Writes in the shape PHP's PDO sends them: every value as untyped text that PostgreSQL
//! parses with the column's own input function (`1`/`0` for booleans, PHP's string form of
//! numbers). Rows are cast from `unnest()`ed text arrays, in the order given, so new rows
//! get ids in the same order as Laravel's multi-row inserts.

use laravel::db::sqlx::{self, PgPool, Postgres};
use serde_json::Value;

use crate::php;

/// A value as PHP binds it: `null`, or its text after `prepareBindings()` (bools as `1`/`0`).
pub type Cell = Option<String>;

pub fn cell(value: &Value) -> Cell {
    match value {
        Value::Null => None,
        Value::Bool(bool) => Some(if *bool { "1" } else { "0" }.into()),
        value => Some(php::to_string(value)),
    }
}

pub fn text(value: impl Into<String>) -> Cell {
    Some(value.into())
}

pub fn int(value: i64) -> Cell {
    Some(value.to_string())
}

pub fn bool(value: bool) -> Cell {
    Some(if value { "1" } else { "0" }.into())
}

pub async fn pool() -> laravel::Result<PgPool> {
    laravel::db::default_connection()?
        .typed::<Postgres>()?
        .native_pool()
        .await
}

/// A column and the PostgreSQL type its text is cast to.
#[derive(Clone, Copy)]
pub struct Column {
    pub name: &'static str,
    pub cast: &'static str,
}

pub const fn column(name: &'static str, cast: &'static str) -> Column {
    Column { name, cast }
}

/// `Model::upsert($rows, uniqueBy: …, update: …)`. `rows[i][j]` is row `i`'s value for
/// `columns[j]`; the caller adds `created_at`/`updated_at` like Eloquent does.
pub async fn upsert(
    pool: &PgPool,
    table: &str,
    columns: &[Column],
    rows: &[Vec<Cell>],
    unique_by: &[&str],
    update: &[&str],
) -> laravel::Result<u64> {
    if rows.is_empty() {
        return Ok(0);
    }

    let quote = |name: &str| format!("\"{name}\"");
    let mut sql = insert_select(table, columns);
    if !unique_by.is_empty() {
        let conflict: Vec<String> = unique_by.iter().map(|name| quote(name)).collect();
        let updates: Vec<String> = update
            .iter()
            .map(|name| format!("{} = \"excluded\".{}", quote(name), quote(name)))
            .collect();
        sql.push_str(&format!(
            " on conflict ({}) do update set {}",
            conflict.join(", "),
            updates.join(", ")
        ));
    }

    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for index in 0..columns.len() {
        let values: Vec<Cell> = rows.iter().map(|row| row[index].clone()).collect();
        query = query.bind(values);
    }

    Ok(query.execute(pool).await?.rows_affected())
}

/// `Model::insertOrIgnore($rows)` (no timestamps): `on conflict do nothing`, in row order.
pub async fn insert_or_ignore<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    table: &str,
    columns: &[Column],
    rows: &[Vec<Cell>],
) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut sql = insert_select(table, columns);
    sql.push_str(" on conflict do nothing");
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for index in 0..columns.len() {
        let values: Vec<Cell> = rows.iter().map(|row| row[index].clone()).collect();
        query = query.bind(values);
    }
    Ok(query.execute(executor).await?.rows_affected())
}

/// `Model::insert($rows)`: a plain multi-row insert, in row order.
pub async fn insert_or_fail<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    table: &str,
    columns: &[Column],
    rows: &[Vec<Cell>],
) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut query = sqlx::query(sqlx::AssertSqlSafe(insert_select(table, columns)));
    for index in 0..columns.len() {
        let values: Vec<Cell> = rows.iter().map(|row| row[index].clone()).collect();
        query = query.bind(values);
    }
    Ok(query.execute(executor).await?.rows_affected())
}

/// `insert into … select … from unnest(…) with ordinality … order by ord`
fn insert_select(table: &str, columns: &[Column]) -> String {
    let names: Vec<String> = columns.iter().map(|column| format!("\"{}\"", column.name)).collect();
    let arrays: Vec<String> = (1..=columns.len()).map(|index| format!("${index}::text[]")).collect();
    let aliases: Vec<String> = (0..columns.len()).map(|index| format!("c{index}")).collect();
    let selects: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(index, column)| format!("c{index}::{}", column.cast))
        .collect();
    format!(
        "insert into \"{table}\" ({}) select {} from unnest({}) with ordinality as t({}, ord) order by ord",
        names.join(", "),
        selects.join(", "),
        arrays.join(", "),
        aliases.join(", "),
    )
}
