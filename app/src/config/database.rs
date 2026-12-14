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

/// What the PostgreSQL client tools (`psql`, `pg_restore`) connect with: the connection's URL,
/// read back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PostgresClient {
    pub host: String,
    pub port: Option<u16>,
    pub username: String,
    pub password: String,
    pub database: String,
}

/// The `postgres` connection's [`PostgresClient`].
pub(crate) fn postgres_client() -> laravel::Result<PostgresClient> {
    let configuration = laravel::db::manager().configuration("postgres")?;
    match configuration.source {
        laravel::config::database::Source::Url(url) => Ok(parse(&url)),
        _ => Err(laravel::Error::msg(
            "The postgres connection isn't configured with a URL",
        )),
    }
}

/// `postgres://user:password@host:port/database`, as [`database`] builds it.
fn parse(url: &str) -> PostgresClient {
    use super::decode_userinfo;

    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (authority, database) = rest.split_once('/').unwrap_or((rest, ""));
    let database = database.split(['?', '#']).next().unwrap_or_default();
    let (userinfo, address) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (username, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    let (host, port) = match address.strip_prefix('[') {
        // An IPv6 address
        Some(bracketed) => {
            let (host, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            (host, port.strip_prefix(':').and_then(|port| port.parse().ok()))
        }
        None => match address.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()),
            None => (address, None),
        },
    };
    PostgresClient {
        host: host.to_owned(),
        port,
        username: decode_userinfo(username),
        password: decode_userinfo(password),
        database: decode_userinfo(database),
    }
}

#[cfg(test)]
mod tests {
    use super::{PostgresClient, parse};

    #[test]
    fn reads_the_url_back() {
        assert_eq!(
            parse("postgres://m3ue:p%40ss%3Aw@db.local:5433/m3ue"),
            PostgresClient {
                host: "db.local".into(),
                port: Some(5433),
                username: "m3ue".into(),
                password: "p@ss:w".into(),
                database: "m3ue".into(),
            }
        );
        assert_eq!(parse("postgres://u:@[::1]:5432/db").host, "::1");
    }
}
