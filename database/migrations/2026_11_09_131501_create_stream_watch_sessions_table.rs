//! PHP's `2026_11_09_131501_create_stream_watch_sessions_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.stream_watch_sessions_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.stream_watch_sessions (
            id bigint NOT NULL,
            user_id bigint NOT NULL,
            playlist_auth_id bigint,
            playlist_viewer_id bigint,
            playlist_type character varying(255),
            playlist_id bigint,
            content_type character varying(16) NOT NULL,
            channel_id bigint,
            episode_id bigint,
            series_id bigint,
            title character varying(512),
            episode_title character varying(512),
            season_number smallint,
            episode_number smallint,
            year smallint,
            tmdb_id bigint,
            imdb_id character varying(20),
            thumbnail_url text,
            programme_title character varying(512),
            proxy_stream_id character varying(128) NOT NULL,
            proxy_client_id character varying(191) NOT NULL,
            username character varying(255),
            ip_address character varying(45),
            user_agent text,
            is_transcoded boolean DEFAULT false NOT NULL,
            is_timeshift boolean DEFAULT false NOT NULL,
            stream_profile_id bigint,
            provider_profile_id bigint,
            media_info json,
            metadata json,
            started_at timestamp(0) without time zone NOT NULL,
            last_seen_at timestamp(0) without time zone,
            ended_at timestamp(0) without time zone,
            duration_seconds integer,
            bytes_served bigint,
            end_reason character varying(32),
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.stream_watch_sessions_id_seq OWNED BY public.stream_watch_sessions.id;"#,
        r#"ALTER TABLE ONLY public.stream_watch_sessions ALTER COLUMN id SET DEFAULT nextval('public.stream_watch_sessions_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.stream_watch_sessions
            ADD CONSTRAINT stream_watch_sessions_pkey PRIMARY KEY (id);"#,
        r#"CREATE INDEX stream_watch_sessions_ended_at_index ON public.stream_watch_sessions USING btree (ended_at);"#,
        r#"CREATE INDEX stream_watch_sessions_playlist_type_playlist_id_index ON public.stream_watch_sessions USING btree (playlist_type, playlist_id);"#,
        r#"CREATE INDEX stream_watch_sessions_proxy_client_id_proxy_stream_id_index ON public.stream_watch_sessions USING btree (proxy_client_id, proxy_stream_id);"#,
        r#"CREATE INDEX stream_watch_sessions_user_id_started_at_index ON public.stream_watch_sessions USING btree (user_id, started_at);"#,
        r#"ALTER TABLE ONLY public.stream_watch_sessions
            ADD CONSTRAINT stream_watch_sessions_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE SET NULL;"#,
        r#"ALTER TABLE ONLY public.stream_watch_sessions
            ADD CONSTRAINT stream_watch_sessions_playlist_viewer_id_foreign FOREIGN KEY (playlist_viewer_id) REFERENCES public.playlist_viewers(id) ON DELETE SET NULL;"#,
        r#"ALTER TABLE ONLY public.stream_watch_sessions
            ADD CONSTRAINT stream_watch_sessions_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
