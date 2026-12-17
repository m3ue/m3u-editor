//! PHP's `2026_12_02_115018_create_rust_failed_jobs_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"CREATE SEQUENCE public.rust_failed_jobs_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1;"#,
        r#"CREATE TABLE public.rust_failed_jobs (
            id bigint NOT NULL,
            job_id character varying(36) NOT NULL,
            connection character varying(255) NOT NULL,
            queue character varying(255) NOT NULL,
            payload text NOT NULL,
            error text NOT NULL,
            failed_at timestamp(0) without time zone NOT NULL
        );"#,
        r#"ALTER SEQUENCE public.rust_failed_jobs_id_seq OWNED BY public.rust_failed_jobs.id;"#,
        r#"ALTER TABLE ONLY public.rust_failed_jobs ALTER COLUMN id SET DEFAULT nextval('public.rust_failed_jobs_id_seq'::regclass);"#,
        r#"ALTER TABLE ONLY public.rust_failed_jobs
            ADD CONSTRAINT rust_failed_jobs_job_id_unique UNIQUE (job_id);"#,
        r#"ALTER TABLE ONLY public.rust_failed_jobs
            ADD CONSTRAINT rust_failed_jobs_pkey PRIMARY KEY (id);"#,
        r#"CREATE INDEX rust_failed_jobs_connection_queue_failed_at_index ON public.rust_failed_jobs USING btree (connection, queue, failed_at);"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
