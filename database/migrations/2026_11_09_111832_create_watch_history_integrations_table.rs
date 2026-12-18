//! PHP's `2026_11_09_111832_create_watch_history_integrations_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.watch_history_integrations_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.watch_history_integrations (
            id bigint NOT NULL,
            user_id bigint NOT NULL,
            name character varying(255) NOT NULL,
            provider character varying(255) NOT NULL,
            enabled boolean DEFAULT true NOT NULL,
            push_progress boolean DEFAULT true NOT NULL,
            account_name character varying(255),
            access_token text,
            refresh_token text,
            token_expires_at timestamp(0) without time zone,
            last_pushed_at timestamp(0) without time zone,
            last_synced_at timestamp(0) without time zone,
            last_error text,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.watch_history_integrations_id_seq OWNED BY public.watch_history_integrations.id;"#,
        r#"ALTER TABLE ONLY public.watch_history_integrations ALTER COLUMN id SET DEFAULT nextval('public.watch_history_integrations_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.watch_history_integrations
            ADD CONSTRAINT watch_history_integrations_pkey PRIMARY KEY (id);"#,
        r#"CREATE INDEX watch_history_integrations_user_id_enabled_index ON public.watch_history_integrations USING btree (user_id, enabled);"#,
        r#"ALTER TABLE ONLY public.watch_history_integrations
            ADD CONSTRAINT watch_history_integrations_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;"#,
        r#"CREATE SEQUENCE public.playlist_auth_watch_history_integration_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.playlist_auth_watch_history_integration (
            id bigint NOT NULL,
            playlist_auth_id bigint CONSTRAINT playlist_auth_watch_history_integrati_playlist_auth_id_not_null NOT NULL,
            watch_history_integration_id bigint CONSTRAINT playlist_auth_watch_history_watch_history_integration__not_null NOT NULL,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.playlist_auth_watch_history_integration_id_seq OWNED BY public.playlist_auth_watch_history_integration.id;"#,
        r#"ALTER TABLE ONLY public.playlist_auth_watch_history_integration ALTER COLUMN id SET DEFAULT nextval('public.playlist_auth_watch_history_integration_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.playlist_auth_watch_history_integration
            ADD CONSTRAINT pa_whi_unique UNIQUE (playlist_auth_id, watch_history_integration_id);"#,
        r#"ALTER TABLE ONLY public.playlist_auth_watch_history_integration
            ADD CONSTRAINT playlist_auth_watch_history_integration_pkey PRIMARY KEY (id);"#,
        r#"ALTER TABLE ONLY public.playlist_auth_watch_history_integration
            ADD CONSTRAINT playlist_auth_watch_history_integration_playlist_auth_id_foreig FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.playlist_auth_watch_history_integration
            ADD CONSTRAINT playlist_auth_watch_history_integration_watch_history_integrati FOREIGN KEY (watch_history_integration_id) REFERENCES public.watch_history_integrations(id) ON DELETE CASCADE;"#,
        r#"CREATE SEQUENCE public.watch_history_sync_states_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.watch_history_sync_states (
            id bigint NOT NULL,
            watch_history_integration_id bigint NOT NULL,
            viewer_watch_progress_id bigint NOT NULL,
            completed boolean DEFAULT false NOT NULL,
            progress numeric(5,2) DEFAULT '0'::numeric NOT NULL,
            pushed_at timestamp(0) without time zone,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.watch_history_sync_states_id_seq OWNED BY public.watch_history_sync_states.id;"#,
        r#"ALTER TABLE ONLY public.watch_history_sync_states ALTER COLUMN id SET DEFAULT nextval('public.watch_history_sync_states_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.watch_history_sync_states
            ADD CONSTRAINT watch_history_sync_states_pkey PRIMARY KEY (id);"#,
        r#"ALTER TABLE ONLY public.watch_history_sync_states
            ADD CONSTRAINT whss_integration_progress_unique UNIQUE (watch_history_integration_id, viewer_watch_progress_id);"#,
        r#"ALTER TABLE ONLY public.watch_history_sync_states
            ADD CONSTRAINT watch_history_sync_states_viewer_watch_progress_id_foreign FOREIGN KEY (viewer_watch_progress_id) REFERENCES public.viewer_watch_progress(id) ON DELETE CASCADE;"#,
        r#"ALTER TABLE ONLY public.watch_history_sync_states
            ADD CONSTRAINT watch_history_sync_states_watch_history_integration_id_foreign FOREIGN KEY (watch_history_integration_id) REFERENCES public.watch_history_integrations(id) ON DELETE CASCADE;"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
