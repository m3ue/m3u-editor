//! Writes in the shape PHP's PDO sends them: every value as untyped text that PostgreSQL
//! parses with the column's own input function (`1`/`0` for booleans, PHP's string form of
//! numbers). Rows are cast from `unnest()`ed text arrays, in the order given, so new rows
//! get ids in the same order as Laravel's multi-row inserts.

use crate::support::json;
use laravel::db::{self, AssertSqlSafe, Selection};
use serde_json::Value;

/// A value as PHP binds it: `null`, or its text after `prepareBindings()` (bools as `1`/`0`).
pub type Cell = Option<String>;

pub fn cell(value: &Value) -> Cell {
    match value {
        Value::Null => None,
        Value::Bool(bool) => Some(if *bool { "1" } else { "0" }.into()),
        value => Some(json::to_string(value)),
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

/// A provider value written to an integer column: PostgreSQL's parse of the text `cell()`
/// gives it, failing the way the database would on anything else.
pub fn integer<T: std::str::FromStr>(value: &Value, column_type: &str) -> Result<Option<T>, String> {
    let Some(text) = cell(value) else {
        return Ok(None);
    };
    text.trim()
        .parse()
        .map(Some)
        .map_err(|_| format!("invalid input syntax for type {column_type}: \"{text}\""))
}

/// A provider value written to a `numeric` column.
pub fn decimal(value: &Value) -> Result<Option<laravel::numeric::Decimal>, String> {
    integer(value, "numeric")
}

/// A provider value written to a `NOT NULL` text column.
pub fn required(value: &Value, column: &str) -> Result<String, String> {
    cell(value).ok_or_else(|| format!("null value in column \"{column}\" violates not-null constraint"))
}

/// The default connection, for the statements the query builder has no form for (`unnest()`
/// inserts, set-based copies): the framework's raw queries, with PostgreSQL's own binds, joining
/// a transaction the task has open.
pub fn connection() -> laravel::Result<laravel::db::Connection> {
    laravel::db::default_connection()
}

/// A PostgreSQL array literal (`{"a",NULL}`) of text values, bound as text and cast in SQL
/// (`$1::text[]`): the framework binds no arrays, and one bound array per column keeps a batch
/// clear of the 65,535-parameter limit.
pub fn text_array<S: AsRef<str>>(values: impl IntoIterator<Item = Option<S>>) -> String {
    let items: Vec<String> = values
        .into_iter()
        .map(|value| match value {
            None => "NULL".to_owned(),
            Some(text) => format!("\"{}\"", text.as_ref().replace('\\', "\\\\").replace('"', "\\\"")),
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

/// A PostgreSQL array literal (`{1,2}`) of integers, bound as text and cast in SQL
/// (`$1::bigint[]`).
pub fn int_array(values: &[i64]) -> String {
    let items: Vec<String> = values.iter().map(i64::to_string).collect();
    format!("{{{}}}", items.join(","))
}

/// Each row's place, from 1, in `order` (SQL of the caller's own, never input), selected as
/// `place`: what a renumbering's `update_from` reads. The query builder has no window functions.
pub fn place(order: &str) -> Selection {
    db::raw!(AssertSqlSafe(format!("row_number() over (order by {order})"))).alias("place")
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

/// `Channel::upsert($rows, uniqueBy: …, update: …)` for the import's channel chunks.
///
/// This one bulk write stays raw SQL: each chunk's column set varies with the source format
/// (and auto sort, stream profiles), which the models' static `row!` can't express, and one
/// `unnest` statement per chunk sidesteps the 65,535-parameter limit of a multi-row `VALUES`.
/// `rows[i][j]` is row `i`'s value for `columns[j]`; the caller adds `created_at`/`updated_at`
/// like Eloquent does.
pub async fn upsert(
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

    let mut query = connection()?.query(AssertSqlSafe(sql));
    for index in 0..columns.len() {
        query = query.bind(text_array(rows.iter().map(|row| row[index].as_deref())));
    }

    Ok(query.statement().await?.rows_affected())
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
