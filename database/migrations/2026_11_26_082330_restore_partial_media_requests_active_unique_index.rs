//! PHP's `2026_11_26_082330_restore_partial_media_requests_active_unique_index` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"DO $$
        DECLARE
            key record;
        BEGIN
            FOR key IN
                SELECT class.relname AS name, constraint_row.conname IS NOT NULL AS is_constraint, index_row.indpred IS NOT NULL AND index_row.indisvalid AS valid_partial
                FROM pg_index index_row
                JOIN pg_class class ON class.oid = index_row.indexrelid
                LEFT JOIN pg_constraint constraint_row ON constraint_row.conindid = index_row.indexrelid AND constraint_row.conrelid = index_row.indrelid
                WHERE index_row.indrelid = 'public.media_requests'::regclass
                  AND index_row.indisunique AND NOT index_row.indisprimary
                  AND (SELECT array_agg(attribute.attname::text ORDER BY position.ordinality)
                       FROM unnest(index_row.indkey) WITH ORDINALITY AS position(attnum, ordinality)
                       JOIN pg_attribute attribute ON attribute.attrelid = index_row.indrelid AND attribute.attnum = position.attnum)
                      = ARRAY['playlist_auth_id', 'arr_integration_id', 'external_id', 'request_type']
            LOOP
                CONTINUE WHEN key.name = 'media_requests_active_unique' AND key.valid_partial;
                IF key.is_constraint THEN
                    EXECUTE format('ALTER TABLE public.media_requests DROP CONSTRAINT %I', key.name);
                ELSE
                    EXECUTE format('DROP INDEX IF EXISTS public.%I', key.name);
                END IF;
            END LOOP;
        END $$"#,
        r#"UPDATE public.media_requests SET status = 'rejected', reviewed_at = now()
        WHERE id IN (
            SELECT id FROM (
                SELECT id, row_number() OVER (
                    PARTITION BY playlist_auth_id, arr_integration_id, external_id, request_type
                    ORDER BY (status = 'approved') DESC, requested_at DESC, id
                ) AS position
                FROM public.media_requests
                WHERE status IN ('pending', 'approved') AND playlist_auth_id IS NOT NULL AND external_id IS NOT NULL
            ) ranked
            WHERE position > 1
        )"#,
        r#"CREATE UNIQUE INDEX IF NOT EXISTS media_requests_active_unique ON public.media_requests USING btree (playlist_auth_id, arr_integration_id, external_id, request_type) WHERE ((status)::text = ANY ((ARRAY['pending'::character varying, 'approved'::character varying])::text[]));"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
