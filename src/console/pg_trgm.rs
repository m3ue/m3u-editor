//! `app:configure-pg-trgm`: pg_trgm set up on an external database, as `db-init.sh` does on
//! the embedded one, so EPG mapping can widen its candidates with trigram similarity.

use laravel::console::{Console, command};
use laravel::db::AssertSqlSafe;

/// The trigram indexes EPG mapping's candidate search uses.
const INDEXES: [(&str, &str); 3] = [
    ("idx_epg_channels_channel_id_trgm", "LOWER(channel_id)"),
    ("idx_epg_channels_name_trgm", "LOWER(name)"),
    ("idx_epg_channels_display_name_trgm", "LOWER(display_name)"),
];

/// Install pg_trgm and fuzzystrmatch, set the database's similarity threshold, and build the
/// EPG channels' trigram indexes. Run it as a role that may (a superuser sets the threshold too).
#[command("app:configure-pg-trgm")]
pub async fn configure_pg_trgm(
    /// pg_trgm's similarity threshold (lower surfaces more typo-tolerant candidates).
    #[arg(long, default_value_t = 0.35)]
    threshold: f64,
    console: &mut Console,
) -> laravel::Result<()> {
    if !(0.0..=1.0).contains(&threshold) {
        return Err(laravel::Error::msg("The threshold must be between 0 and 1."));
    }
    let client = crate::config::postgres_client()?;
    let connection = laravel::db::default_connection()?;
    console.info(format!(
        "Connected to {}@{} as {}.",
        client.database, client.host, client.username
    ));

    for statement in [
        "CREATE EXTENSION IF NOT EXISTS fuzzystrmatch",
        "CREATE EXTENSION IF NOT EXISTS pg_trgm",
    ] {
        connection
            .query(AssertSqlSafe(statement.to_owned()))
            .unprepared()
            .await?;
    }
    console.info("Installed the pg_trgm and fuzzystrmatch extensions.");

    let database = client.database.replace('"', "\"\"");
    let set_threshold = format!("ALTER DATABASE \"{database}\" SET pg_trgm.similarity_threshold = {threshold}");
    match connection.query(AssertSqlSafe(set_threshold)).unprepared().await {
        Ok(_) => console.info(format!("Set pg_trgm.similarity_threshold = {threshold}.")),
        // 42501 (insufficient_privilege): setting an extension's parameter on the database needs
        // a superuser or GRANT SET ON PARAMETER, even for its owner. The extension still works.
        Err(error) if error.to_string().contains("42501") || error.to_string().contains("permission denied") => {
            console.warn(format!(
                "The '{}' role can't set the database-wide pg_trgm.similarity_threshold default (needs superuser or GRANT SET ON PARAMETER). EPG mapping still works, with Postgres's default (0.3) instead of {threshold}. Run this again as a superuser to set it.",
                client.username
            ));
        }
        Err(error) => return Err(error),
    }

    // CONCURRENTLY keeps epg_channels writable while each builds (an EPG import may be running)
    for (index, expression) in INDEXES {
        connection
            .query(AssertSqlSafe(format!(
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS {index} ON epg_channels USING gin ({expression} gin_trgm_ops)"
            )))
            .unprepared()
            .await?;
        console.info(format!("Built {index}."));
    }
    connection
        .query(AssertSqlSafe("ANALYZE epg_channels".to_owned()))
        .unprepared()
        .await?;

    console.success("pg_trgm is configured. EPG mapping widens its candidates with it from now on, no restart needed.");
    Ok(())
}
