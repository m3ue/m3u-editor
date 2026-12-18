//! PHP's `2026_11_18_120547_create_series_failovers_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.series_failovers_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.series_failovers (
            id bigint NOT NULL,
            user_id bigint NOT NULL,
            series_id bigint NOT NULL,
            series_failover_id bigint NOT NULL,
            sort integer DEFAULT 0,
            metadata jsonb,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.series_failovers_id_seq OWNED BY public.series_failovers.id;"#,
        r#"ALTER TABLE ONLY public.series_failovers ALTER COLUMN id SET DEFAULT nextval('public.series_failovers_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.series_failovers
            ADD CONSTRAINT series_failovers_pkey PRIMARY KEY (id);"#,
        r#"ALTER TABLE ONLY public.series_failovers
            ADD CONSTRAINT series_failovers_series_id_series_failover_id_unique UNIQUE (series_id, series_failover_id);"#,
        r#"CREATE INDEX series_failovers_series_failover_id_index ON public.series_failovers USING btree (series_failover_id);"#,
        r#"ALTER TABLE ONLY public.series_failovers
            ADD CONSTRAINT series_failovers_series_failover_id_foreign FOREIGN KEY (series_failover_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.series_failovers
            ADD CONSTRAINT series_failovers_series_id_foreign FOREIGN KEY (series_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.series_failovers
            ADD CONSTRAINT series_failovers_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;"#,
        r#"UPDATE public.playlists SET auto_merge_config = auto_merge_config || jsonb_build_object('merge_vod', true) WHERE auto_merge_channels_enabled = true AND jsonb_typeof(auto_merge_config) = 'object' AND auto_merge_config ->> 'merge_key' = 'tmdb_id' AND (auto_merge_config -> 'merge_vod') IS NULL"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
