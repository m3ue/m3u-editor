//! PHP's `2026_11_09_150637_create_tv_client_profiles_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.tv_client_profiles_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.tv_client_profiles (
            id bigint NOT NULL,
            user_id bigint NOT NULL,
            name character varying(255) NOT NULL,
            description character varying(255),
            is_default boolean DEFAULT false NOT NULL,
            settings json,
            created_at timestamp(0) without time zone,
            updated_at timestamp(0) without time zone
        );"#,
        r#"ALTER SEQUENCE public.tv_client_profiles_id_seq OWNED BY public.tv_client_profiles.id;"#,
        r#"ALTER TABLE ONLY public.tv_client_profiles ALTER COLUMN id SET DEFAULT nextval('public.tv_client_profiles_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.tv_client_profiles
            ADD CONSTRAINT tv_client_profiles_pkey PRIMARY KEY (id);"#,
        r#"CREATE INDEX tv_client_profiles_user_id_is_default_index ON public.tv_client_profiles USING btree (user_id, is_default);"#,
        r#"ALTER TABLE ONLY public.tv_client_profiles
            ADD CONSTRAINT tv_client_profiles_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
