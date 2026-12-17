//! The schema dump loads as the app's own database role, not a superuser: the container's
//! `db-init.sh` creates the extensions as `postgres`, then `migrate` loads the dump as the app's
//! role, which doesn't own them. `pg_dump` writes a `COMMENT ON EXTENSION` for each, which only
//! the extension's owner may run (#1906), so a fresh dump must have them taken out.

#[test]
fn the_schema_dump_comments_on_no_extension() {
    let dump = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/database/schema/postgres-schema.sql"
    ))
    .expect("the schema dump");
    let comments: Vec<&str> = dump
        .lines()
        .filter(|line| line.starts_with("COMMENT ON EXTENSION"))
        .collect();
    assert!(
        comments.is_empty(),
        "Remove these from the schema dump; only the extension's owner may run them: {comments:?}"
    );
}
