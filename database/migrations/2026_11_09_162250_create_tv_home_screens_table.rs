//! PHP's `2026_11_09_162250_create_tv_home_screens_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.tv_home_screens_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.tv_home_screens (
            id bigint NOT NULL,
            user_id bigint NOT NULL,
            playlist_id bigint,
            custom_playlist_id bigint,
            merged_playlist_id bigint,
            playlist_alias_id bigint,
            name character varying(255) NOT NULL,
            description character varying(255),
            mode character varying(255) DEFAULT 'default'::character varying NOT NULL,
            sections json,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.tv_home_screens_id_seq OWNED BY public.tv_home_screens.id;"#,
        r#"ALTER TABLE ONLY public.tv_home_screens ALTER COLUMN id SET DEFAULT nextval('public.tv_home_screens_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_custom_playlist_id_unique UNIQUE (custom_playlist_id);"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_merged_playlist_id_unique UNIQUE (merged_playlist_id);"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_pkey PRIMARY KEY (id);"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_playlist_alias_id_unique UNIQUE (playlist_alias_id);"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_playlist_id_unique UNIQUE (playlist_id);"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_playlist_alias_id_foreign FOREIGN KEY (playlist_alias_id) REFERENCES public.playlist_aliases(id) ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.tv_home_screens
            ADD CONSTRAINT tv_home_screens_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
