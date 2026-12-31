//! `GetDatabaseSchemaTool` and `ExecuteDatabaseQueryTool`: the tables (a user's own, or every one
//! for an admin) and structured selects, updates and deletes on them. Changes wait for the user's
//! approval.

use futures_util::future::BoxFuture;
use laravel::db::{self, Condition, Values, col};
use serde_json::{Value, json};

use super::records::{bound, columns};
use super::write_guard;
use crate::copilot::{Context, Tool, integer, json_argument, schema, string};

/// The longest select result the model gets back.
const MAX_RESULT_BYTES: usize = 15000;

async fn tables() -> laravel::Result<Vec<String>> {
    let rows: Vec<(String,)> = db::table("information_schema.tables")
        .select(["table_name"])
        .filter(col("table_schema").eq("public") & col("table_type").eq("BASE TABLE"))
        .order_by(col("table_name").asc())
        .get()
        .await?;
    Ok(rows.into_iter().map(|(name,)| name).collect())
}

pub struct Schema;

impl Tool for Schema {
    fn name(&self) -> &'static str {
        "get_database_schema"
    }

    fn label(&self) -> &'static str {
        "Read the database schema"
    }

    fn description(&self, _: &Context) -> String {
        "Get the database schema (list of tables and their columns). Useful before writing structured SQL queries. If you are not an admin, you will only see user-scoped tables.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({"table": {"type": "string", "description": "Optional. The name of a specific table to get the schema for. If omitted, returns all accessible tables."}}),
            &[],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let tables = tables().await?;
            let admin = context.user.is_admin;
            if let Some(table) = string(&arguments, "table") {
                if !tables.contains(&table) {
                    return Ok(format!("Error: Table '{table}' not found in the database."));
                }
                let columns = columns(&table).await?;
                if !admin && !columns.iter().any(|column| column == "user_id") {
                    return Ok(format!(
                        "Error: You do not have permission to access table '{table}' because it is not scoped to a user account."
                    ));
                }
                return Ok(format!("Table: {table}\nColumns: {}\n", columns.join(", ")));
            }
            let mut text = String::new();
            for table in tables {
                let columns = columns(&table).await?;
                if !admin && !columns.iter().any(|column| column == "user_id") {
                    continue;
                }
                text.push_str(&format!("Table: {table} ({})\n", columns.join(", ")));
            }
            Ok(if text.is_empty() {
                "No accessible tables found.".to_owned()
            } else {
                text
            })
        })
    }
}

pub struct Query;

const OPERATORS: &[&str] = &["=", "!=", "<>", "<", "<=", ">", ">=", "like", "ilike", "not like"];

impl Tool for Query {
    fn name(&self) -> &'static str {
        "execute_database_query"
    }

    fn label(&self) -> &'static str {
        "Query the database"
    }

    fn description(&self, _: &Context) -> String {
        "Execute a structured database query (select, update, delete). Use this to dump or modify specific records accurately. Always use get_database_schema first to know the table name and columns. Updates and deletes wait for the user's approval.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "table": {"type": "string", "description": "The database table to query."},
                "action": {"type": "string", "enum": ["select", "update", "delete"], "description": "The action to perform."},
                "where": {"type": "array", "description": "Where conditions, all of which must hold. Example: [{\"column\": \"playlist_id\", \"operator\": \"=\", \"value\": \"5\"}]", "items": {"type": "object", "properties": {"column": {"type": "string"}, "operator": {"type": "string"}, "value": {"type": "string"}}}},
                "columns": {"type": "array", "items": {"type": "string"}, "description": "Columns to return for a select. Defaults to every column."},
                "update_data": {"type": "object", "description": "The columns and values an update sets."},
                "limit": {"type": "integer", "description": "Optional limit for select queries. Defaults to 50."},
            }),
            &["table", "action"],
        )
    }

    fn approval(&self, arguments: &Value) -> Option<String> {
        (string(arguments, "action").unwrap_or_default().to_lowercase() != "select")
            .then(|| "This query changes records in your database.".to_owned())
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let table = string(&arguments, "table").unwrap_or_default();
            let action = string(&arguments, "action").unwrap_or_default().to_lowercase();
            if !tables().await?.contains(&table) {
                return Ok(format!("Error: Table '{table}' does not exist."));
            }
            let columns = columns(&table).await?;
            let scoped = columns.iter().any(|column| column == "user_id");
            if !scoped && !context.user.is_admin {
                return Ok(format!(
                    "Error: You do not have permission to query table '{table}' as it is not user-scoped."
                ));
            }
            if !write_guard::may_open(&table, &context.user) {
                return Ok(format!("Error: You do not have permission to query table '{table}'."));
            }
            let mut conditions: Vec<Condition> = Vec::new();
            let wheres = match json_argument(&arguments, "where") {
                Some(Value::Array(wheres)) => wheres,
                _ => Vec::new(),
            };
            for (index, condition) in wheres.iter().enumerate() {
                let (Some(column), Some(operator)) = (string(condition, "column"), string(condition, "operator"))
                else {
                    return Ok(format!(
                        "Error: WHERE condition at index {index} is missing required keys (column, operator, value)."
                    ));
                };
                if !columns.contains(&column) {
                    return Ok(format!("Error: Column '{column}' does not exist in table '{table}'."));
                }
                let operator = operator.to_lowercase();
                if !OPERATORS.contains(&operator.as_str()) {
                    return Ok(format!("Error: Unsupported operator '{operator}'."));
                }
                let value = bound(&condition["value"]);
                let column = col(format!("t.{column}").as_str());
                conditions.push(match (operator.as_str(), value) {
                    (_, None) if operator == "=" => column.is_null(),
                    (_, None) => column.is_not_null(),
                    ("=", Some(value)) => column.eq(value),
                    ("!=" | "<>", Some(value)) => column.ne(value),
                    ("<", Some(value)) => column.lt(value),
                    ("<=", Some(value)) => column.le(value),
                    (">", Some(value)) => column.gt(value),
                    (">=", Some(value)) => column.ge(value),
                    ("not like", Some(value)) => !column.like(value.as_str()),
                    (_, Some(value)) => column.like(value.as_str()),
                });
            }
            let query = db::table(format!("{table} as t").as_str())
                .when(scoped, |query| query.filter(col("t.user_id").eq(context.user.id)))
                .when(!conditions.is_empty(), |query| {
                    query.filter(db::all(conditions.clone()))
                });
            let result = match action.as_str() {
                "select" => select(query, &arguments).await,
                "update" | "delete" if conditions.is_empty() => {
                    return Ok(format!(
                        "Error: WHERE conditions are required for {action} action to prevent accidental mass changes. Use a select query first to verify the rows you intend to change."
                    ));
                }
                "update" => {
                    let Some(Value::Object(data)) = json_argument(&arguments, "update_data") else {
                        return Ok(
                            "Error: update_data is required and must be an object for update action.".to_owned(),
                        );
                    };
                    let mut fields = Vec::new();
                    for (column, value) in data {
                        if column == "user_id" && !context.user.is_admin {
                            continue;
                        }
                        if !columns.contains(&column) {
                            return Ok(format!("Error: Column '{column}' does not exist in table '{table}'."));
                        }
                        fields.push((column, bound(&value)));
                    }
                    if fields.is_empty() {
                        return Ok("Error: update_data has nothing to set.".to_owned());
                    }
                    if let Some(message) = write_guard::refusal(&table, &fields, &context.user).await? {
                        return Ok(format!("Error: {message}"));
                    }
                    let mut values = Values::new();
                    for (column, value) in fields {
                        values = values.set(column.as_str(), value);
                    }
                    query
                        .update(values)
                        .await
                        .map(|affected| format!("Successfully updated {affected} rows."))
                }
                "delete" => query
                    .delete()
                    .await
                    .map(|affected| format!("Successfully deleted {affected} rows.")),
                _ => {
                    return Ok(format!(
                        "Error: Unsupported action '{action}'. Use select, update, or delete."
                    ));
                }
            };
            Ok(result.unwrap_or_else(|error| format!("Error executing query: {error}")))
        })
    }
}

async fn select(query: db::Builder, arguments: &Value) -> laravel::Result<String> {
    let limit = integer(arguments, "limit").unwrap_or(50).max(1);
    let picked: Vec<String> = match json_argument(arguments, "columns") {
        Some(Value::Array(columns)) => columns
            .iter()
            .filter_map(Value::as_str)
            .filter(|column| *column != "*")
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    // `row_to_json()` reads every column of any table, which the query builder can't select
    // generically
    let rows: Vec<(String,)> = query
        .select([db::raw!("row_to_json(t)::text").alias("row")])
        .limit(limit as u64)
        .get()
        .await?;
    let rows: Vec<Value> = rows
        .into_iter()
        .filter_map(|(text,)| serde_json::from_str::<Value>(&text).ok())
        .map(|row| match (&row, picked.is_empty()) {
            (Value::Object(columns), false) => Value::Object(
                columns
                    .iter()
                    .filter(|(name, _)| picked.contains(name))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            ),
            _ => row,
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&rows).unwrap_or_default();
    if text.len() > MAX_RESULT_BYTES {
        let mut cut = MAX_RESULT_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n... [truncated] ...");
    }
    Ok(text)
}
