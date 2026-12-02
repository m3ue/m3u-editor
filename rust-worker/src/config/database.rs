use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};

use super::encode_userinfo;

/// The editor's PostgreSQL connection, from its `DB_HOST`, `DB_PORT`, `DB_DATABASE`,
/// `DB_USERNAME` and `DB_PASSWORD`.
#[config::section]
fn database(env: &Env) -> Database {
    let host: String = env.get("DB_HOST").unwrap_or_else(|| "127.0.0.1".into());
    let port: u16 = env.get("DB_PORT").unwrap_or(5432);
    let name: String = env.get("DB_DATABASE").unwrap_or_else(|| "m3ue".into());
    let username: String = env.get("DB_USERNAME").unwrap_or_else(|| "m3ue".into());
    let password: String = env.get("DB_PASSWORD").unwrap_or_default();

    let mut database = Database::from_env(&Env::default());
    database.default = "postgres".into();
    database.add_connection(
        "postgres",
        ConnectionConfig::new(format!(
            "postgres://{}:{}@{host}:{port}/{}",
            encode_userinfo(&username),
            encode_userinfo(&password),
            encode_userinfo(&name),
        )),
    );

    database
}
