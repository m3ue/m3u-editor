//! PHP's `2026_11_03_112131_create_viewer_sports_follows_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.viewer_sports_follows_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.viewer_sports_follows (
            id bigint NOT NULL,
            playlist_viewer_id bigint NOT NULL,
            team_key character varying(120) NOT NULL,
            league_id character varying(80) NOT NULL,
            team_id character varying(40) NOT NULL,
            name character varying(255) NOT NULL,
            followed_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.viewer_sports_follows_id_seq OWNED BY public.viewer_sports_follows.id;"#,
        r#"ALTER TABLE ONLY public.viewer_sports_follows ALTER COLUMN id SET DEFAULT nextval('public.viewer_sports_follows_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.viewer_sports_follows
            ADD CONSTRAINT viewer_sports_follows_pkey PRIMARY KEY (id);"#,
        r#"ALTER TABLE ONLY public.viewer_sports_follows
            ADD CONSTRAINT viewer_sports_follows_playlist_viewer_id_team_key_unique UNIQUE (playlist_viewer_id, team_key);"#,
        r#"ALTER TABLE ONLY public.viewer_sports_follows
            ADD CONSTRAINT viewer_sports_follows_playlist_viewer_id_foreign FOREIGN KEY (playlist_viewer_id) REFERENCES public.playlist_viewers(id) ON DELETE CASCADE;"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
