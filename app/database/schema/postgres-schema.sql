--
-- PostgreSQL database dump
--

\restrict eMWkuhAb5BfcwPrmMdU0IOMCRfcgIODncwoT4dNRgjVbnEl5mJW9u5SHyatRqud

-- Dumped from database version 18.6
-- Dumped by pg_dump version 18.6

SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Name: fuzzystrmatch; Type: EXTENSION; Schema: -; Owner: -
--

CREATE EXTENSION IF NOT EXISTS fuzzystrmatch WITH SCHEMA public;


--
-- Name: EXTENSION fuzzystrmatch; Type: COMMENT; Schema: -; Owner: -
--

COMMENT ON EXTENSION fuzzystrmatch IS 'determine similarities and distance between strings';


--
-- Name: pg_trgm; Type: EXTENSION; Schema: -; Owner: -
--

CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public;


--
-- Name: EXTENSION pg_trgm; Type: COMMENT; Schema: -; Owner: -
--

COMMENT ON EXTENSION pg_trgm IS 'text similarity measurement and index searching based on trigrams';


--
-- Name: m3u_natural_sort_key(text); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.m3u_natural_sort_key(input text) RETURNS text
    LANGUAGE plpgsql IMMUTABLE
    AS $_$
DECLARE
    result TEXT := '';
    digits TEXT := '';
    ch TEXT;
    lowered TEXT;
    i INT;
    len INT;
BEGIN
    IF input IS NULL THEN
        RETURN NULL;
    END IF;

    lowered := lower(input);
    len := char_length(lowered);
    i := 1;
    WHILE i <= len LOOP
        ch := substr(lowered, i, 1);
        IF ch ~ '^[0-9]$' THEN
            digits := digits || ch;
        ELSE
            IF digits <> '' THEN
                result := result || lpad(digits, 12, '0');
                digits := '';
            END IF;
            result := result || ch;
        END IF;
        i := i + 1;
    END LOOP;

    IF digits <> '' THEN
        result := result || lpad(digits, 12, '0');
    END IF;

    RETURN result;
END;
$_$;


SET default_tablespace = '';

SET default_table_access_method = heap;

--
-- Name: aed_profiles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.aed_profiles (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    title_regex character varying(255),
    time_regex character varying(255),
    time_format character varying(255),
    source_timezone character varying(255) DEFAULT 'UTC'::character varying NOT NULL,
    date_regex character varying(255),
    date_format character varying(255),
    team_delimiter character varying(255),
    logo_url character varying(255),
    event_duration_minutes smallint DEFAULT '180'::smallint NOT NULL,
    output_timezone character varying(255) DEFAULT 'UTC'::character varying NOT NULL,
    title_format character varying(255) DEFAULT '{title}'::character varying NOT NULL,
    description_format character varying(255),
    no_event_format character varying(255),
    pre_event_format character varying(255),
    post_event_format character varying(255),
    category character varying(255),
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    override boolean DEFAULT true NOT NULL,
    dummy_epg_days smallint,
    sports_matching boolean DEFAULT false NOT NULL,
    sports_league_ids json,
    sports_title_format character varying(255),
    sports_event_duration_minutes smallint
);


--
-- Name: aed_profiles_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.aed_profiles_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: aed_profiles_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.aed_profiles_id_seq OWNED BY public.aed_profiles.id;


--
-- Name: agent_conversation_messages; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_conversation_messages (
    id character varying(36) NOT NULL,
    conversation_id character varying(36) NOT NULL,
    participant_type character varying(255),
    participant_id bigint,
    agent character varying(255) NOT NULL,
    role character varying(25) NOT NULL,
    content text NOT NULL,
    attachments text NOT NULL,
    tool_calls text NOT NULL,
    tool_results text NOT NULL,
    usage text NOT NULL,
    meta text NOT NULL,
    approval_state text,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: agent_conversations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_conversations (
    id character varying(36) NOT NULL,
    participant_type character varying(255),
    participant_id bigint,
    title character varying(255) NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: aio_streams_match_profiles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.aio_streams_match_profiles (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    description character varying(255),
    rules json,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: aio_streams_match_profiles_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.aio_streams_match_profiles_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: aio_streams_match_profiles_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.aio_streams_match_profiles_id_seq OWNED BY public.aio_streams_match_profiles.id;


--
-- Name: arr_cache_movies; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.arr_cache_movies (
    id bigint NOT NULL,
    arr_integration_id bigint NOT NULL,
    tmdb_id integer NOT NULL,
    arr_movie_id integer NOT NULL,
    left_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: arr_cache_movies_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.arr_cache_movies_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: arr_cache_movies_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.arr_cache_movies_id_seq OWNED BY public.arr_cache_movies.id;


--
-- Name: arr_integrations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.arr_integrations (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    type character varying(255) NOT NULL,
    url character varying(255) NOT NULL,
    api_key text NOT NULL,
    quality_profile_id integer,
    quality_profile_name character varying(255),
    root_folder_path character varying(255),
    enabled boolean DEFAULT true NOT NULL,
    guest_enabled boolean DEFAULT false NOT NULL,
    last_test_at timestamp(0) without time zone,
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    webhook_secret character varying(255),
    cache_enabled boolean DEFAULT false NOT NULL,
    cache_cleanup boolean DEFAULT false NOT NULL,
    cache_failback boolean DEFAULT false NOT NULL,
    is_default_cache_target boolean DEFAULT false NOT NULL
);


--
-- Name: arr_integrations_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.arr_integrations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: arr_integrations_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.arr_integrations_id_seq OWNED BY public.arr_integrations.id;


--
-- Name: arr_queue_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.arr_queue_events (
    id bigint NOT NULL,
    arr_integration_id bigint NOT NULL,
    user_id bigint NOT NULL,
    download_id character varying(255),
    external_id character varying(255),
    title character varying(255) NOT NULL,
    event_type character varying(255) NOT NULL,
    status character varying(255) NOT NULL,
    quality character varying(255),
    release_title character varying(255),
    size bigint DEFAULT '0'::bigint NOT NULL,
    progress smallint DEFAULT '0'::smallint NOT NULL,
    last_event_at timestamp(0) without time zone NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: arr_queue_events_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.arr_queue_events_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: arr_queue_events_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.arr_queue_events_id_seq OWNED BY public.arr_queue_events.id;


--
-- Name: assets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.assets (
    id bigint NOT NULL,
    disk character varying(64) NOT NULL,
    path character varying(255) NOT NULL,
    source character varying(64) NOT NULL,
    name character varying(255) NOT NULL,
    extension character varying(32),
    mime_type character varying(255),
    size_bytes bigint,
    is_image boolean DEFAULT false NOT NULL,
    last_modified_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: assets_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.assets_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: assets_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.assets_id_seq OWNED BY public.assets.id;


--
-- Name: authenticatables; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authenticatables (
    id bigint NOT NULL,
    playlist_auth_id bigint NOT NULL,
    authenticatable_type character varying(255) NOT NULL,
    authenticatable_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: authenticatables_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.authenticatables_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: authenticatables_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.authenticatables_id_seq OWNED BY public.authenticatables.id;


--
-- Name: bouquet_playlist_alias; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.bouquet_playlist_alias (
    id bigint NOT NULL,
    bouquet_id bigint NOT NULL,
    playlist_alias_id bigint NOT NULL
);


--
-- Name: bouquet_playlist_alias_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.bouquet_playlist_alias_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: bouquet_playlist_alias_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.bouquet_playlist_alias_id_seq OWNED BY public.bouquet_playlist_alias.id;


--
-- Name: bouquets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.bouquets (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint,
    custom_playlist_id bigint,
    name character varying(255) NOT NULL,
    description text,
    group_selections jsonb,
    auto_include_new_live boolean DEFAULT false NOT NULL,
    auto_include_new_vod boolean DEFAULT false NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    merged_playlist_id bigint,
    auto_include_live_patterns jsonb,
    auto_include_vod_patterns jsonb,
    kind character varying(255) DEFAULT 'allow'::character varying NOT NULL
);


--
-- Name: bouquets_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.bouquets_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: bouquets_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.bouquets_id_seq OWNED BY public.bouquets.id;


--
-- Name: breezy_sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.breezy_sessions (
    id bigint NOT NULL,
    authenticatable_type character varying(255) NOT NULL,
    authenticatable_id bigint NOT NULL,
    panel_id character varying(255),
    guard character varying(255),
    ip_address character varying(45),
    user_agent text,
    expires_at timestamp(0) without time zone,
    two_factor_secret text,
    two_factor_recovery_codes text,
    two_factor_confirmed_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: breezy_sessions_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.breezy_sessions_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: breezy_sessions_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.breezy_sessions_id_seq OWNED BY public.breezy_sessions.id;


--
-- Name: cache; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.cache (
    key character varying(255) NOT NULL,
    value text NOT NULL,
    expiration integer NOT NULL
);


--
-- Name: cache_locks; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.cache_locks (
    key character varying(255) NOT NULL,
    owner character varying(255) NOT NULL,
    expiration integer NOT NULL
);


--
-- Name: cached_content_file_dynamic_groups; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.cached_content_file_dynamic_groups (
    id bigint NOT NULL,
    cached_content_file_id bigint CONSTRAINT cached_content_file_dynamic_gro_cached_content_file_id_not_null NOT NULL,
    dynamic_group_id bigint NOT NULL,
    dropped_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: cached_content_file_dynamic_groups_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.cached_content_file_dynamic_groups_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: cached_content_file_dynamic_groups_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.cached_content_file_dynamic_groups_id_seq OWNED BY public.cached_content_file_dynamic_groups.id;


--
-- Name: cached_content_files; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.cached_content_files (
    id bigint NOT NULL,
    uuid uuid NOT NULL,
    user_id bigint,
    playlist_id bigint,
    cacheable_type character varying(255) NOT NULL,
    cacheable_id bigint NOT NULL,
    content_type character varying(255) NOT NULL,
    tmdb_id character varying(255),
    tvdb_id character varying(255),
    season_number integer,
    episode_number integer,
    quality character varying(255),
    content_fingerprint character varying(255) NOT NULL,
    title character varying(500),
    disk character varying(255),
    file_path character varying(255),
    file_size_bytes bigint,
    bytes_downloaded bigint,
    bytes_expected bigint,
    bytes_per_second bigint,
    last_progress_at timestamp(0) without time zone,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    last_verified_at timestamp(0) without time zone,
    last_failed_at timestamp(0) without time zone,
    last_error_message text,
    failure_count integer DEFAULT 0 NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    managed_by character varying(255),
    source character varying(255) DEFAULT 'provider'::character varying NOT NULL,
    arr_integration_id bigint,
    arr_requested_at timestamp(0) without time zone,
    last_played_at timestamp(0) without time zone
);


--
-- Name: cached_content_files_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.cached_content_files_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: cached_content_files_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.cached_content_files_id_seq OWNED BY public.cached_content_files.id;


--
-- Name: categories; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.categories (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    name_internal character varying(255) NOT NULL,
    source_category_id integer,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    enabled boolean DEFAULT false NOT NULL,
    import_batch_no character varying(255),
    stream_file_setting_id bigint,
    sort_order numeric(12,4) DEFAULT '9999'::numeric NOT NULL,
    is_merged boolean DEFAULT false NOT NULL,
    parent_id bigint
);


--
-- Name: categories_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.categories_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: categories_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.categories_id_seq OWNED BY public.categories.id;


--
-- Name: channel_custom_playlist; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.channel_custom_playlist (
    channel_id bigint NOT NULL,
    custom_playlist_id bigint NOT NULL,
    channel_number integer,
    sort numeric(10,4),
    channel_minor smallint,
    auto_synced_playlist_id bigint
);


--
-- Name: channel_failovers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.channel_failovers (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    channel_failover_id bigint NOT NULL,
    sort integer DEFAULT 0,
    metadata jsonb,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: channel_failovers_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.channel_failovers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: channel_failovers_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.channel_failovers_id_seq OWNED BY public.channel_failovers.id;


--
-- Name: channel_scrubber_log_channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.channel_scrubber_log_channels (
    id bigint NOT NULL,
    channel_scrubber_log_id bigint NOT NULL,
    channel_id bigint,
    title character varying(255) NOT NULL,
    url text NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: channel_scrubber_log_channels_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.channel_scrubber_log_channels_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: channel_scrubber_log_channels_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.channel_scrubber_log_channels_id_seq OWNED BY public.channel_scrubber_log_channels.id;


--
-- Name: channel_scrubber_logs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.channel_scrubber_logs (
    id bigint NOT NULL,
    channel_scrubber_id bigint NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint,
    status character varying(255) DEFAULT 'processing'::character varying NOT NULL,
    channel_count bigint DEFAULT '0'::bigint NOT NULL,
    dead_count bigint DEFAULT '0'::bigint NOT NULL,
    disabled_count bigint DEFAULT '0'::bigint NOT NULL,
    runtime double precision,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    live_count bigint DEFAULT '0'::bigint NOT NULL,
    CONSTRAINT channel_scrubber_logs_status_check CHECK (((status)::text = ANY (ARRAY[('processing'::character varying)::text, ('completed'::character varying)::text, ('cancelled'::character varying)::text, ('failed'::character varying)::text])))
);


--
-- Name: channel_scrubber_logs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.channel_scrubber_logs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: channel_scrubber_logs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.channel_scrubber_logs_id_seq OWNED BY public.channel_scrubber_logs.id;


--
-- Name: channel_scrubbers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.channel_scrubbers (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    uuid uuid,
    errors text,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    processing boolean DEFAULT false NOT NULL,
    progress double precision DEFAULT '0'::double precision NOT NULL,
    sync_time double precision,
    user_id bigint NOT NULL,
    playlist_id bigint,
    include_vod boolean DEFAULT false NOT NULL,
    scan_all boolean DEFAULT false NOT NULL,
    check_method character varying(255) DEFAULT 'http'::character varying NOT NULL,
    recurring boolean DEFAULT false NOT NULL,
    channel_count bigint DEFAULT '0'::bigint NOT NULL,
    dead_count bigint DEFAULT '0'::bigint NOT NULL,
    last_run_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    use_batching boolean DEFAULT false NOT NULL,
    probe_timeout smallint DEFAULT '10'::smallint NOT NULL,
    disable_dead boolean DEFAULT true NOT NULL,
    enable_live boolean DEFAULT false NOT NULL,
    protect_failover_channels boolean DEFAULT true NOT NULL,
    rebuild_failovers_after_scan boolean DEFAULT false NOT NULL,
    CONSTRAINT channel_scrubbers_check_method_check CHECK (((check_method)::text = ANY (ARRAY[('http'::character varying)::text, ('ffprobe'::character varying)::text]))),
    CONSTRAINT channel_scrubbers_status_check CHECK (((status)::text = ANY (ARRAY[('pending'::character varying)::text, ('processing'::character varying)::text, ('completed'::character varying)::text, ('failed'::character varying)::text, ('cancelled'::character varying)::text])))
);


--
-- Name: channel_scrubbers_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.channel_scrubbers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: channel_scrubbers_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.channel_scrubbers_id_seq OWNED BY public.channel_scrubbers.id;


--
-- Name: channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.channels (
    id bigint NOT NULL,
    title text,
    name text,
    enabled boolean DEFAULT false NOT NULL,
    channel integer,
    shift integer DEFAULT 0,
    url text,
    logo text,
    "group" text,
    group_internal text,
    stream_id text,
    lang text,
    country text,
    user_id bigint NOT NULL,
    playlist_id bigint,
    group_id bigint,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    import_batch_no text,
    epg_channel_id bigint,
    title_custom text,
    name_custom text,
    logo_type character varying(255) DEFAULT 'channel'::character varying NOT NULL,
    url_custom text,
    stream_id_custom text,
    sort numeric(12,4),
    extvlcopt jsonb,
    kodidrop jsonb,
    new boolean DEFAULT false NOT NULL,
    catchup text,
    catchup_source text,
    station_id text,
    custom_playlist_id bigint,
    is_custom boolean DEFAULT false NOT NULL,
    tvg_shift text,
    is_vod boolean DEFAULT false NOT NULL,
    container_extension text,
    year text,
    rating text,
    rating_5based double precision,
    source_id text,
    info jsonb,
    movie_data jsonb,
    logo_internal text,
    sync_settings jsonb,
    sync_location character varying(255),
    last_metadata_fetch timestamp(0) without time zone,
    tmdb_id character varying(255),
    tvdb_id character varying(255),
    imdb_id character varying(255),
    network_id bigint,
    epg_map_enabled boolean DEFAULT true NOT NULL,
    can_merge boolean DEFAULT true NOT NULL,
    stream_file_setting_id bigint,
    stream_stats jsonb,
    stream_stats_probed_at timestamp(0) without time zone,
    probe_enabled boolean DEFAULT true NOT NULL,
    uuid character varying(36),
    enable_proxy boolean DEFAULT false NOT NULL,
    stream_profile_id bigint,
    dvr_recording_id bigint,
    edition character varying(255),
    tvg_type character varying(255),
    last_scrubbed_at timestamp(0) without time zone,
    last_scrubber_live boolean,
    aed_profile_id bigint,
    aio_integration_id bigint,
    aio_item_id character varying(255),
    aio_type character varying(255),
    aio_resolution_status character varying(255),
    aio_last_resolved_at timestamp(0) without time zone,
    is_aio_failover_clone boolean DEFAULT false NOT NULL,
    channel_minor smallint,
    source_added_at timestamp(0) without time zone,
    proxy_options jsonb,
    aio_match_profile_id bigint,
    catchup_channel_id bigint,
    stream_type character varying(255)
);


--
-- Name: channels_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.channels_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: channels_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.channels_id_seq OWNED BY public.channels.id;


--
-- Name: copilot_agent_memories; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_agent_memories (
    id character(26) NOT NULL,
    participant_type character varying(150) NOT NULL,
    participant_id bigint NOT NULL,
    panel_id character varying(100) NOT NULL,
    tenant_type character varying(150),
    tenant_id bigint,
    key character varying(150) NOT NULL,
    value text NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: copilot_audit_logs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_audit_logs (
    id character(26) NOT NULL,
    conversation_id character(26),
    participant_type character varying(255) NOT NULL,
    participant_id bigint NOT NULL,
    panel_id character varying(255) NOT NULL,
    tenant_type character varying(255),
    tenant_id bigint,
    action character varying(255) NOT NULL,
    resource_type character varying(255),
    record_key character varying(255),
    payload json,
    ip_address character varying(255),
    created_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);


--
-- Name: copilot_conversations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_conversations (
    id character(26) NOT NULL,
    participant_type character varying(255) NOT NULL,
    participant_id bigint NOT NULL,
    panel_id character varying(255) NOT NULL,
    tenant_type character varying(255),
    tenant_id bigint,
    title character varying(255),
    metadata json,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: copilot_messages; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_messages (
    id character(26) NOT NULL,
    conversation_id character(26) NOT NULL,
    role character varying(255) NOT NULL,
    content text,
    metadata json,
    input_tokens integer,
    output_tokens integer,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    rating character varying(255)
);


--
-- Name: copilot_rate_limits; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_rate_limits (
    id character(26) NOT NULL,
    panel_id character varying(100) NOT NULL,
    tenant_type character varying(150),
    tenant_id bigint,
    participant_type character varying(150),
    participant_id bigint,
    max_messages_per_hour integer DEFAULT 60 NOT NULL,
    max_messages_per_day integer DEFAULT 500 NOT NULL,
    max_tokens_per_hour integer DEFAULT 100000 NOT NULL,
    max_tokens_per_day integer DEFAULT 1000000 NOT NULL,
    is_blocked boolean DEFAULT false NOT NULL,
    copilot_enabled boolean DEFAULT true NOT NULL,
    blocked_until timestamp(0) without time zone,
    blocked_reason character varying(255),
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: copilot_token_usages; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_token_usages (
    id character(26) NOT NULL,
    conversation_id character(26),
    participant_type character varying(255) NOT NULL,
    participant_id bigint NOT NULL,
    panel_id character varying(255) NOT NULL,
    tenant_type character varying(255),
    tenant_id bigint,
    input_tokens integer DEFAULT 0 NOT NULL,
    output_tokens integer DEFAULT 0 NOT NULL,
    total_tokens integer DEFAULT 0 NOT NULL,
    model character varying(255),
    provider character varying(255),
    usage_date date NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: copilot_tool_calls; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.copilot_tool_calls (
    id character(26) NOT NULL,
    message_id character(26) NOT NULL,
    tool_name character varying(255) NOT NULL,
    tool_input json,
    tool_output text,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    requires_approval boolean DEFAULT false NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    provider_id character varying(255)
);


--
-- Name: custom_playlists; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.custom_playlists (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    uuid character varying(36) NOT NULL,
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    auto_channel_increment boolean DEFAULT false NOT NULL,
    channel_start integer DEFAULT 1 NOT NULL,
    enable_proxy boolean DEFAULT false NOT NULL,
    streams integer DEFAULT 1 NOT NULL,
    id_channel_by character varying(255) DEFAULT 'stream_id'::character varying NOT NULL,
    dummy_epg boolean DEFAULT false NOT NULL,
    dummy_epg_length character varying(255),
    short_urls_enabled boolean DEFAULT false NOT NULL,
    short_urls jsonb,
    user_agent character varying(255),
    proxy_options jsonb,
    available_streams integer DEFAULT 0 NOT NULL,
    include_series_in_m3u boolean DEFAULT false,
    enable_logo_proxy boolean DEFAULT false NOT NULL,
    stream_profile_id bigint,
    custom_headers jsonb,
    vod_stream_profile_id bigint,
    include_vod_in_m3u boolean DEFAULT true,
    strict_live_ts boolean DEFAULT false,
    include_networks_in_m3u boolean DEFAULT false NOT NULL,
    use_sticky_session boolean DEFAULT false,
    disable_m3u_xtream_format boolean DEFAULT false NOT NULL,
    processing_config jsonb,
    output_tvg_type boolean DEFAULT false NOT NULL,
    dummy_epg_fallback_order json,
    aiostreams_integration_id bigint,
    force_channel_numbering boolean DEFAULT false NOT NULL,
    dummy_epg_days smallint,
    hdhr_enabled boolean DEFAULT true NOT NULL,
    m3u_enabled boolean DEFAULT true NOT NULL,
    xapi_enabled boolean DEFAULT true NOT NULL,
    xmltv_enabled boolean DEFAULT true NOT NULL,
    sort_by_channel_number boolean DEFAULT false NOT NULL,
    default_auth_mode character varying(255) DEFAULT 'uuid'::character varying NOT NULL,
    default_auth_password character varying(255),
    internal_auth_secret character varying(255),
    CONSTRAINT custom_playlists_id_channel_by_check CHECK (((id_channel_by)::text = ANY (ARRAY[('stream_id'::character varying)::text, ('channel_id'::character varying)::text, ('name'::character varying)::text, ('title'::character varying)::text, ('number'::character varying)::text])))
);


--
-- Name: custom_playlists_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.custom_playlists_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: custom_playlists_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.custom_playlists_id_seq OWNED BY public.custom_playlists.id;


--
-- Name: device_authorizations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.device_authorizations (
    id bigint NOT NULL,
    device_code character varying(64) NOT NULL,
    user_code character varying(16) NOT NULL,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    playlist_auth_id bigint,
    approved_by_user_id bigint,
    approved_ip character varying(45),
    requested_ip character varying(45),
    poll_attempts integer DEFAULT 0 NOT NULL,
    last_polled_at timestamp(0) without time zone,
    interval_seconds smallint DEFAULT '5'::smallint NOT NULL,
    expires_at timestamp(0) without time zone NOT NULL,
    consumed_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    playlist_auth_ids json
);


--
-- Name: device_authorizations_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.device_authorizations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: device_authorizations_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.device_authorizations_id_seq OWNED BY public.device_authorizations.id;


--
-- Name: dvr_recording_rules; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dvr_recording_rules (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    dvr_setting_id bigint NOT NULL,
    type character varying(255) DEFAULT 'once'::character varying NOT NULL,
    programme_id character varying(255),
    series_title character varying(255),
    channel_id bigint,
    epg_channel_id bigint,
    new_only boolean DEFAULT false NOT NULL,
    priority smallint DEFAULT '50'::smallint NOT NULL,
    start_early_seconds integer,
    end_late_seconds integer,
    keep_last smallint,
    enabled boolean DEFAULT true NOT NULL,
    manual_start timestamp with time zone,
    manual_end timestamp with time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    playlist_auth_id bigint,
    series_key character varying(191),
    normalized_title character varying(191),
    series_mode character varying(20) DEFAULT 'all'::character varying NOT NULL,
    match_mode character varying(20) DEFAULT 'contains'::character varying NOT NULL,
    tmdb_id character varying(50),
    source_channel_id bigint,
    enable_comskip boolean,
    sports_dedup_days smallint
);


--
-- Name: dvr_recording_rules_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.dvr_recording_rules_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: dvr_recording_rules_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.dvr_recording_rules_id_seq OWNED BY public.dvr_recording_rules.id;


--
-- Name: dvr_recordings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dvr_recordings (
    id bigint NOT NULL,
    uuid uuid NOT NULL,
    user_id bigint NOT NULL,
    dvr_setting_id bigint NOT NULL,
    dvr_recording_rule_id bigint,
    channel_id bigint,
    status character varying(255) DEFAULT 'scheduled'::character varying NOT NULL,
    title character varying(255) NOT NULL,
    subtitle character varying(255),
    description text,
    season smallint,
    episode smallint,
    scheduled_start timestamp with time zone NOT NULL,
    scheduled_end timestamp with time zone NOT NULL,
    actual_start timestamp with time zone,
    actual_end timestamp with time zone,
    duration_seconds integer,
    file_path character varying(255),
    file_size_bytes bigint,
    stream_url text,
    metadata json,
    error_message text,
    programme_start timestamp with time zone,
    programme_end timestamp with time zone,
    epg_programme_data json,
    pid integer,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    temp_path character varying(255),
    temp_manifest_path character varying(255),
    post_processing_step character varying(255),
    proxy_network_id character varying(255),
    playlist_auth_id bigint,
    series_key character varying(191),
    normalized_title character varying(191),
    user_cancelled boolean DEFAULT false NOT NULL,
    attempt_count smallint DEFAULT '1'::smallint NOT NULL,
    programme_uid character varying(64),
    file_missing_since timestamp(0) without time zone
);


--
-- Name: dvr_recordings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.dvr_recordings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: dvr_recordings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.dvr_recordings_id_seq OWNED BY public.dvr_recordings.id;


--
-- Name: dvr_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dvr_settings (
    id bigint NOT NULL,
    playlist_id bigint,
    user_id bigint NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    storage_disk character varying(255) DEFAULT 'dvr'::character varying NOT NULL,
    max_concurrent_recordings smallint DEFAULT '2'::smallint NOT NULL,
    default_start_early_seconds smallint DEFAULT '30'::smallint NOT NULL,
    default_end_late_seconds smallint DEFAULT '30'::smallint NOT NULL,
    enable_metadata_enrichment boolean DEFAULT true NOT NULL,
    tmdb_api_key text,
    global_disk_quota_gb integer,
    retention_days smallint,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    use_proxy boolean DEFAULT false NOT NULL,
    dvr_output_format character varying(255) DEFAULT 'ts'::character varying NOT NULL,
    generate_nfo_files boolean DEFAULT false NOT NULL,
    enable_comskip boolean DEFAULT false NOT NULL,
    comskip_ini_path character varying(255),
    include_disabled_channels boolean DEFAULT false NOT NULL,
    default_series_mode character varying(20) DEFAULT 'unique_se'::character varying NOT NULL,
    default_series_keep_last smallint,
    custom_playlist_id bigint,
    merged_playlist_id bigint,
    transcode_recordings boolean DEFAULT false NOT NULL,
    sports_dedup_days smallint
);


--
-- Name: dvr_settings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.dvr_settings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: dvr_settings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.dvr_settings_id_seq OWNED BY public.dvr_settings.id;


--
-- Name: dynamic_group_item_snapshots; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dynamic_group_item_snapshots (
    id bigint NOT NULL,
    dynamic_group_id bigint NOT NULL,
    sync_run_id bigint,
    item_type character varying(255) NOT NULL,
    item_id bigint NOT NULL,
    captured_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);


--
-- Name: dynamic_group_item_snapshots_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.dynamic_group_item_snapshots_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: dynamic_group_item_snapshots_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.dynamic_group_item_snapshots_id_seq OWNED BY public.dynamic_group_item_snapshots.id;


--
-- Name: dynamic_group_items; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dynamic_group_items (
    id bigint NOT NULL,
    dynamic_group_id bigint NOT NULL,
    item_type character varying(255) NOT NULL,
    item_id bigint NOT NULL,
    "position" integer DEFAULT 0 NOT NULL
);


--
-- Name: dynamic_group_items_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.dynamic_group_items_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: dynamic_group_items_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.dynamic_group_items_id_seq OWNED BY public.dynamic_group_items.id;


--
-- Name: dynamic_groups; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dynamic_groups (
    id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    user_id bigint NOT NULL,
    type character varying(255) NOT NULL,
    source character varying(255) NOT NULL,
    name character varying(255) NOT NULL,
    tmdb_params json,
    sort_order integer DEFAULT 0 NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    last_synced_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: dynamic_groups_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.dynamic_groups_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: dynamic_groups_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.dynamic_groups_id_seq OWNED BY public.dynamic_groups.id;


--
-- Name: emby_library_mappings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.emby_library_mappings (
    id bigint NOT NULL,
    uuid uuid NOT NULL,
    media_server_integration_id bigint NOT NULL,
    user_id bigint NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    source_kind character varying(32) NOT NULL,
    source_identifier character varying(255) NOT NULL,
    source_label character varying(255) NOT NULL,
    target_library_id character varying(255),
    target_library_name character varying(255) NOT NULL,
    collection_type character varying(16) NOT NULL,
    output_path character varying(1024) NOT NULL,
    is_managed boolean DEFAULT false NOT NULL,
    options json NOT NULL,
    last_planned_revision character varying(64),
    last_applied_revision character varying(64),
    last_success_at timestamp(0) without time zone,
    status character varying(32) DEFAULT 'idle'::character varying NOT NULL,
    status_summary character varying(500),
    error_summary character varying(500),
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    library_create_requested_at timestamp(0) without time zone
);


--
-- Name: emby_library_mappings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.emby_library_mappings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: emby_library_mappings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.emby_library_mappings_id_seq OWNED BY public.emby_library_mappings.id;


--
-- Name: epg_channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.epg_channels (
    id bigint NOT NULL,
    name text NOT NULL,
    display_name text,
    lang text,
    channel_id text,
    epg_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    import_batch_no character varying(255),
    user_id bigint NOT NULL,
    icon text,
    additional_display_names jsonb,
    icon_custom text,
    name_custom text,
    display_name_custom text,
    source_id character varying(32)
);


--
-- Name: epg_channels_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.epg_channels_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: epg_channels_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.epg_channels_id_seq OWNED BY public.epg_channels.id;


--
-- Name: epg_map_candidates; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.epg_map_candidates (
    id bigint NOT NULL,
    epg_map_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    epg_channel_id bigint,
    original_name character varying(255) NOT NULL,
    normalized_name character varying(255) DEFAULT ''::character varying NOT NULL,
    top_confidence smallint DEFAULT '0'::smallint NOT NULL,
    top_reason character varying(255) DEFAULT ''::character varying NOT NULL,
    top_matched_value character varying(255) DEFAULT ''::character varying NOT NULL,
    top_normalized_value character varying(255) DEFAULT ''::character varying NOT NULL,
    is_exact boolean DEFAULT false NOT NULL,
    automatic_match boolean DEFAULT false NOT NULL,
    alternatives json,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    applied_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: epg_map_candidates_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.epg_map_candidates_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: epg_map_candidates_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.epg_map_candidates_id_seq OWNED BY public.epg_map_candidates.id;


--
-- Name: epg_maps; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.epg_maps (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    uuid uuid NOT NULL,
    errors text,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    processing boolean DEFAULT false NOT NULL,
    progress double precision DEFAULT '0'::double precision NOT NULL,
    sync_time double precision,
    user_id bigint NOT NULL,
    epg_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    channel_count integer DEFAULT 0 NOT NULL,
    mapped_count integer DEFAULT 0 NOT NULL,
    override boolean DEFAULT false NOT NULL,
    recurring boolean DEFAULT false NOT NULL,
    playlist_id bigint,
    mapped_at timestamp(0) without time zone,
    settings jsonb,
    total_channel_count bigint,
    current_mapped_count bigint,
    channels jsonb,
    candidates_building boolean DEFAULT false NOT NULL,
    candidates_built_at timestamp(0) without time zone,
    candidates_progress double precision DEFAULT '0'::double precision NOT NULL,
    group_ids jsonb,
    CONSTRAINT epg_maps_status_check CHECK (((status)::text = ANY (ARRAY[('pending'::character varying)::text, ('processing'::character varying)::text, ('completed'::character varying)::text, ('failed'::character varying)::text])))
);


--
-- Name: epg_maps_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.epg_maps_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: epg_maps_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.epg_maps_id_seq OWNED BY public.epg_maps.id;


--
-- Name: epg_programmes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.epg_programmes (
    id bigint NOT NULL,
    epg_id bigint NOT NULL,
    epg_channel_id character varying(500) NOT NULL,
    title character varying(500) NOT NULL,
    subtitle character varying(500),
    description text,
    category character varying(255),
    start_time timestamp(0) without time zone NOT NULL,
    end_time timestamp(0) without time zone,
    episode_num character varying(255),
    season smallint,
    episode smallint,
    is_new boolean DEFAULT false NOT NULL,
    icon character varying(500),
    rating character varying(50),
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    previously_shown boolean DEFAULT false NOT NULL,
    premiere boolean DEFAULT false NOT NULL,
    tmdb_id character varying(50)
);


--
-- Name: epg_programmes_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.epg_programmes_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: epg_programmes_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.epg_programmes_id_seq OWNED BY public.epg_programmes.id;


--
-- Name: epgs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.epgs (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    url character varying(255),
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    import_batch_no character varying(255),
    synced timestamp(0) without time zone,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    errors text,
    uploads text,
    sync_time double precision,
    uuid uuid,
    auto_sync boolean DEFAULT true NOT NULL,
    progress double precision DEFAULT '100'::double precision NOT NULL,
    processing boolean DEFAULT false NOT NULL,
    sync_interval character varying(255) DEFAULT '24hr'::character varying NOT NULL,
    user_agent text,
    disable_ssl_verification boolean DEFAULT false NOT NULL,
    preferred_local character varying(255),
    is_cached boolean DEFAULT false NOT NULL,
    source_type character varying(255) DEFAULT 'url'::character varying NOT NULL,
    sd_username character varying(255),
    sd_password character varying(255),
    sd_country character varying(3),
    sd_postal_code character varying(255),
    sd_lineup_id character varying(255),
    sd_token character varying(255),
    sd_token_expires_at timestamp(0) without time zone,
    sd_last_sync timestamp(0) without time zone,
    sd_station_ids json,
    sd_errors json,
    sd_progress double precision DEFAULT '0'::double precision NOT NULL,
    sd_days_to_import bigint DEFAULT '3'::bigint NOT NULL,
    cache_meta json,
    cache_progress double precision DEFAULT '100'::double precision NOT NULL,
    channel_count integer DEFAULT 0 NOT NULL,
    programme_count integer DEFAULT 0 NOT NULL,
    sd_metadata jsonb,
    processing_started_at timestamp(0) without time zone,
    processing_phase character varying(255),
    sd_debug boolean DEFAULT false NOT NULL,
    is_merged boolean DEFAULT false NOT NULL,
    auto_resync_on_failure boolean DEFAULT false NOT NULL,
    auto_resync_retries smallint DEFAULT '3'::smallint NOT NULL,
    resync_attempt smallint DEFAULT '0'::smallint NOT NULL,
    sd_login_cooldown_until timestamp(0) without time zone,
    playlist_id bigint,
    optimize_import boolean DEFAULT false NOT NULL,
    cache_time double precision,
    sd_lineup_ids json,
    sd_auth_blocked_code smallint,
    sd_auth_blocked_message text,
    sd_backoff_attempts smallint DEFAULT '0'::smallint NOT NULL,
    sd_cooldown_reason character varying(32),
    CONSTRAINT epgs_source_type_check CHECK (((source_type)::text = ANY (ARRAY[('url'::character varying)::text, ('schedules_direct'::character varying)::text]))),
    CONSTRAINT epgs_status_check CHECK (((status)::text = ANY (ARRAY[('pending'::character varying)::text, ('processing'::character varying)::text, ('completed'::character varying)::text, ('failed'::character varying)::text])))
);


--
-- Name: COLUMN epgs.processing_phase; Type: COMMENT; Schema: public; Owner: -
--

COMMENT ON COLUMN public.epgs.processing_phase IS 'import, cache, or null';


--
-- Name: epgs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.epgs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: epgs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.epgs_id_seq OWNED BY public.epgs.id;


--
-- Name: episode_failovers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.episode_failovers (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    episode_id bigint NOT NULL,
    episode_failover_id bigint NOT NULL,
    sort integer DEFAULT 0,
    metadata jsonb,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: episode_failovers_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.episode_failovers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: episode_failovers_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.episode_failovers_id_seq OWNED BY public.episode_failovers.id;


--
-- Name: episodes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.episodes (
    id bigint NOT NULL,
    title character varying(255),
    new boolean DEFAULT true NOT NULL,
    source_episode_id bigint,
    import_batch_no character varying(255) NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    series_id bigint NOT NULL,
    season_id bigint NOT NULL,
    episode_num integer,
    container_extension character varying(255),
    url text,
    custom_sid character varying(255),
    added character varying(255),
    season integer,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    info jsonb,
    enabled boolean DEFAULT true NOT NULL,
    plot text,
    cover character varying(255),
    tmdb_id integer,
    dvr_recording_id bigint,
    stream_stats json,
    stream_stats_probed_at timestamp(0) without time zone,
    probe_enabled boolean DEFAULT true NOT NULL,
    is_custom boolean DEFAULT false NOT NULL,
    aio_item_id character varying(255),
    aio_air_date timestamp(0) without time zone,
    aio_resolution_status character varying(255),
    aio_last_resolved_at timestamp(0) without time zone,
    is_aio_failover_clone boolean DEFAULT false NOT NULL,
    stream_stats_inferred_from_id bigint
);


--
-- Name: episodes_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.episodes_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: episodes_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.episodes_id_seq OWNED BY public.episodes.id;


--
-- Name: exports; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.exports (
    id bigint NOT NULL,
    completed_at timestamp(0) without time zone,
    file_disk character varying(255) NOT NULL,
    file_name character varying(255),
    exporter character varying(255) NOT NULL,
    processed_rows integer DEFAULT 0 NOT NULL,
    total_rows integer NOT NULL,
    successful_rows integer DEFAULT 0 NOT NULL,
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: exports_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.exports_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: exports_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.exports_id_seq OWNED BY public.exports.id;


--
-- Name: extension_plugin_run_logs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.extension_plugin_run_logs (
    id bigint NOT NULL,
    extension_plugin_run_id bigint NOT NULL,
    level character varying(255) DEFAULT 'info'::character varying NOT NULL,
    message text NOT NULL,
    context json,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: extension_plugin_run_logs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.extension_plugin_run_logs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: extension_plugin_run_logs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.extension_plugin_run_logs_id_seq OWNED BY public.extension_plugin_run_logs.id;


--
-- Name: extension_plugin_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.extension_plugin_runs (
    id bigint NOT NULL,
    extension_plugin_id bigint NOT NULL,
    user_id bigint,
    trigger character varying(255) DEFAULT 'manual'::character varying NOT NULL,
    invocation_type character varying(255) DEFAULT 'action'::character varying NOT NULL,
    action character varying(255),
    hook character varying(255),
    dry_run boolean DEFAULT false NOT NULL,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    payload json,
    result json,
    summary text,
    started_at timestamp(0) without time zone,
    finished_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    progress smallint DEFAULT '0'::smallint NOT NULL,
    progress_message text,
    run_state json,
    last_heartbeat_at timestamp(0) without time zone,
    cancel_requested boolean DEFAULT false NOT NULL,
    cancel_requested_at timestamp(0) without time zone,
    cancelled_at timestamp(0) without time zone,
    stale_at timestamp(0) without time zone
);


--
-- Name: extension_plugin_runs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.extension_plugin_runs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: extension_plugin_runs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.extension_plugin_runs_id_seq OWNED BY public.extension_plugin_runs.id;


--
-- Name: extension_plugins; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.extension_plugins (
    id bigint NOT NULL,
    plugin_id character varying(255) NOT NULL,
    name character varying(255) NOT NULL,
    version character varying(255),
    api_version character varying(255),
    description text,
    entrypoint character varying(255),
    class_name character varying(255),
    capabilities json,
    hooks json,
    actions json,
    settings_schema json,
    settings json,
    source_type character varying(255) DEFAULT 'local'::character varying NOT NULL,
    path character varying(255),
    available boolean DEFAULT true NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    validation_status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    validation_errors json,
    last_discovered_at timestamp(0) without time zone,
    last_validated_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    data_ownership json,
    installation_status character varying(255) DEFAULT 'installed'::character varying NOT NULL,
    last_cleanup_mode character varying(255),
    uninstalled_at timestamp(0) without time zone,
    permissions json,
    schema_definition json,
    trust_state character varying(255) DEFAULT 'pending_review'::character varying NOT NULL,
    trust_reason text,
    trusted_at timestamp(0) without time zone,
    trusted_by_user_id bigint,
    blocked_at timestamp(0) without time zone,
    blocked_by_user_id bigint,
    integrity_status character varying(255) DEFAULT 'unknown'::character varying NOT NULL,
    manifest_hash character varying(64),
    entrypoint_hash character varying(64),
    plugin_hash character varying(64),
    trusted_hashes json,
    integrity_verified_at timestamp(0) without time zone,
    repository character varying(255),
    latest_version character varying(255),
    latest_release_url text,
    latest_release_sha256 character varying(64),
    latest_release_metadata json,
    update_check_enabled boolean DEFAULT true NOT NULL,
    last_update_check_at timestamp(0) without time zone,
    api_endpoints json
);


--
-- Name: extension_plugins_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.extension_plugins_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: extension_plugins_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.extension_plugins_id_seq OWNED BY public.extension_plugins.id;


--
-- Name: failed_import_rows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.failed_import_rows (
    id bigint NOT NULL,
    data json NOT NULL,
    import_id bigint NOT NULL,
    validation_error text,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: failed_import_rows_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.failed_import_rows_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: failed_import_rows_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.failed_import_rows_id_seq OWNED BY public.failed_import_rows.id;


--
-- Name: failed_jobs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.failed_jobs (
    id bigint NOT NULL,
    uuid character varying(255) NOT NULL,
    connection text NOT NULL,
    queue text NOT NULL,
    payload text NOT NULL,
    exception text NOT NULL,
    failed_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL
);


--
-- Name: failed_jobs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.failed_jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: failed_jobs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.failed_jobs_id_seq OWNED BY public.failed_jobs.id;


--
-- Name: groups; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.groups (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    import_batch_no character varying(255),
    name_internal character varying(255),
    custom boolean DEFAULT false NOT NULL,
    new boolean DEFAULT false NOT NULL,
    sort_order numeric(12,4) DEFAULT '9999'::numeric NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    type character varying(255),
    stream_file_setting_id bigint,
    deleted_at timestamp(0) without time zone,
    stream_profile_id bigint,
    aed_profile_id bigint,
    source_group_id bigint,
    is_merged boolean DEFAULT false NOT NULL,
    parent_id bigint
);


--
-- Name: groups_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.groups_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: groups_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.groups_id_seq OWNED BY public.groups.id;


--
-- Name: imports; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.imports (
    id bigint NOT NULL,
    completed_at timestamp(0) without time zone,
    file_name character varying(255) NOT NULL,
    file_path character varying(255) NOT NULL,
    importer character varying(255) NOT NULL,
    processed_rows integer DEFAULT 0 NOT NULL,
    total_rows integer NOT NULL,
    successful_rows integer DEFAULT 0 NOT NULL,
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: imports_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.imports_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: imports_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.imports_id_seq OWNED BY public.imports.id;


--
-- Name: job_batches; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.job_batches (
    id character varying(255) NOT NULL,
    name character varying(255) NOT NULL,
    total_jobs integer NOT NULL,
    pending_jobs integer NOT NULL,
    failed_jobs integer NOT NULL,
    failed_job_ids text NOT NULL,
    options text,
    cancelled_at integer,
    created_at integer NOT NULL,
    finished_at integer
);


--
-- Name: jobs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.jobs (
    id bigint NOT NULL,
    queue character varying(255) NOT NULL,
    payload text NOT NULL,
    attempts smallint NOT NULL,
    reserved_at integer,
    available_at integer NOT NULL,
    created_at integer NOT NULL
);


--
-- Name: jobs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: jobs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.jobs_id_seq OWNED BY public.jobs.id;


--
-- Name: media_requests; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.media_requests (
    id bigint NOT NULL,
    playlist_auth_id bigint,
    arr_integration_id bigint NOT NULL,
    title character varying(255) NOT NULL,
    external_id character varying(255),
    request_type character varying(255) NOT NULL,
    season_number smallint,
    episode_number smallint,
    payload jsonb NOT NULL,
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    notes text,
    requested_at timestamp(0) without time zone NOT NULL,
    reviewed_at timestamp(0) without time zone,
    reviewed_by_user_id bigint,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: media_requests_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.media_requests_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: media_requests_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.media_requests_id_seq OWNED BY public.media_requests.id;


--
-- Name: media_server_integrations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.media_server_integrations (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    type character varying(255) NOT NULL,
    host character varying(255),
    port integer DEFAULT 8096 NOT NULL,
    api_key text,
    enabled boolean DEFAULT true NOT NULL,
    ssl boolean DEFAULT false NOT NULL,
    genre_handling character varying(255) DEFAULT 'primary'::character varying NOT NULL,
    import_movies boolean DEFAULT true NOT NULL,
    import_series boolean DEFAULT true NOT NULL,
    last_synced_at timestamp(0) without time zone,
    sync_stats jsonb,
    user_id bigint NOT NULL,
    playlist_id bigint,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    auto_sync boolean DEFAULT true NOT NULL,
    sync_interval character varying(255) DEFAULT '0 */6 * * *'::character varying NOT NULL,
    progress integer DEFAULT 0 NOT NULL,
    movie_progress integer DEFAULT 0 NOT NULL,
    series_progress integer DEFAULT 0 NOT NULL,
    status character varying(255) DEFAULT 'idle'::character varying NOT NULL,
    total_movies integer DEFAULT 0 NOT NULL,
    total_series integer DEFAULT 0 NOT NULL,
    available_libraries jsonb,
    selected_library_ids jsonb,
    local_media_paths jsonb,
    metadata_source character varying(255) DEFAULT 'tmdb'::character varying NOT NULL,
    scan_recursive boolean DEFAULT true NOT NULL,
    video_extensions jsonb,
    auto_fetch_metadata boolean DEFAULT true NOT NULL,
    webdav_username character varying(255),
    webdav_password character varying(255),
    plex_management_enabled boolean DEFAULT false NOT NULL,
    plex_dvr_id character varying(255),
    plex_machine_id character varying(255),
    plex_dvr_tuners json,
    webdav_base_path character varying(255),
    skip_ssl_verify boolean DEFAULT false NOT NULL,
    use_torrent_parser boolean DEFAULT false NOT NULL,
    manifest_url text,
    aiostreams_catalogs jsonb,
    aiostreams_logo text,
    aiostreams_enable_all_catalogs boolean DEFAULT true CONSTRAINT media_server_integrations_aiostreams_enable_all_catalo_not_null NOT NULL,
    aiostreams_selected_catalog_ids jsonb,
    emby_publisher_writable_paths json,
    emby_publisher_capabilities_updated_at timestamp(0) without time zone,
    emby_managed_setup_binding_id bigint,
    emby_managed_setup_root character varying(1024),
    emby_managed_setup_capability_version smallint,
    emby_managed_setup_contract_version smallint,
    aiostreams_meta_id_prefixes jsonb,
    aiostreams_tmdb_enrich boolean DEFAULT true NOT NULL,
    auth_method character varying(255) DEFAULT 'api_key'::character varying NOT NULL,
    server_username character varying(255),
    server_user_id character varying(255),
    aiostreams_movie_profile_id bigint,
    aiostreams_series_profile_id bigint
);


--
-- Name: media_server_integrations_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.media_server_integrations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: media_server_integrations_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.media_server_integrations_id_seq OWNED BY public.media_server_integrations.id;


--
-- Name: media_source_matches; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.media_source_matches (
    id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    media_server_integration_id bigint NOT NULL,
    channel_id bigint,
    episode_id bigint,
    media_channel_id bigint,
    media_episode_id bigint,
    match_key character varying(255) NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: media_source_matches_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.media_source_matches_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: media_source_matches_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.media_source_matches_id_seq OWNED BY public.media_source_matches.id;


--
-- Name: merged_epg_epg; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.merged_epg_epg (
    merged_epg_id bigint NOT NULL,
    epg_id bigint NOT NULL,
    sort_order integer DEFAULT 0 NOT NULL
);


--
-- Name: merged_playlist_playlist; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.merged_playlist_playlist (
    merged_playlist_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    include_live boolean DEFAULT true NOT NULL,
    include_vod boolean DEFAULT true NOT NULL,
    include_series boolean DEFAULT true NOT NULL,
    only_unmatched boolean DEFAULT false NOT NULL
);


--
-- Name: merged_playlists; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.merged_playlists (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    uuid character varying(36) NOT NULL,
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    auto_channel_increment boolean DEFAULT false NOT NULL,
    channel_start integer DEFAULT 1 NOT NULL,
    enable_proxy boolean DEFAULT false NOT NULL,
    streams integer DEFAULT 1 NOT NULL,
    id_channel_by character varying(255) DEFAULT 'stream_id'::character varying NOT NULL,
    dummy_epg boolean DEFAULT false NOT NULL,
    dummy_epg_length character varying(255),
    short_urls_enabled boolean DEFAULT false NOT NULL,
    short_urls jsonb,
    user_agent character varying(255),
    proxy_options jsonb,
    include_series_in_m3u boolean DEFAULT false,
    enable_logo_proxy boolean DEFAULT false NOT NULL,
    stream_profile_id bigint,
    custom_headers jsonb,
    vod_stream_profile_id bigint,
    include_vod_in_m3u boolean DEFAULT true,
    strict_live_ts boolean DEFAULT false,
    available_streams integer DEFAULT 0 NOT NULL,
    include_networks_in_m3u boolean DEFAULT false NOT NULL,
    use_sticky_session boolean DEFAULT false,
    disable_m3u_xtream_format boolean DEFAULT false NOT NULL,
    output_tvg_type boolean DEFAULT false NOT NULL,
    dummy_epg_fallback_order json,
    aiostreams_integration_id bigint,
    force_channel_numbering boolean DEFAULT false NOT NULL,
    dummy_epg_days smallint,
    hdhr_enabled boolean DEFAULT true NOT NULL,
    m3u_enabled boolean DEFAULT true NOT NULL,
    xapi_enabled boolean DEFAULT true NOT NULL,
    xmltv_enabled boolean DEFAULT true NOT NULL,
    sort_by_channel_number boolean DEFAULT false NOT NULL,
    default_auth_mode character varying(255) DEFAULT 'uuid'::character varying NOT NULL,
    default_auth_password character varying(255),
    internal_auth_secret character varying(255),
    CONSTRAINT merged_playlists_id_channel_by_check CHECK (((id_channel_by)::text = ANY (ARRAY[('stream_id'::character varying)::text, ('channel_id'::character varying)::text, ('name'::character varying)::text, ('title'::character varying)::text, ('number'::character varying)::text])))
);


--
-- Name: merged_playlists_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.merged_playlists_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: merged_playlists_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.merged_playlists_id_seq OWNED BY public.merged_playlists.id;


--
-- Name: migrations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.migrations (
    id integer NOT NULL,
    migration character varying(255) NOT NULL,
    batch integer NOT NULL
);


--
-- Name: migrations_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.migrations_id_seq
    AS integer
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: migrations_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.migrations_id_seq OWNED BY public.migrations.id;


--
-- Name: network_content; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.network_content (
    id bigint NOT NULL,
    network_id bigint NOT NULL,
    contentable_type character varying(255) NOT NULL,
    contentable_id bigint NOT NULL,
    sort_order integer DEFAULT 0 NOT NULL,
    weight integer DEFAULT 1 NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    pin_day_of_week character varying(255),
    pin_time_of_day character varying(255),
    chain_id bigint,
    preferred_audio_track character varying(255),
    preferred_subtitle_track character varying(255)
);


--
-- Name: network_content_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.network_content_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: network_content_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.network_content_id_seq OWNED BY public.network_content.id;


--
-- Name: network_programmes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.network_programmes (
    id bigint NOT NULL,
    network_id bigint NOT NULL,
    title character varying(255) NOT NULL,
    description text,
    image character varying(255),
    start_time timestamp(0) without time zone NOT NULL,
    end_time timestamp(0) without time zone NOT NULL,
    duration_seconds integer NOT NULL,
    contentable_type character varying(255) NOT NULL,
    contentable_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    sort_order integer DEFAULT 0 NOT NULL,
    pinned_start_time timestamp(0) without time zone
);


--
-- Name: network_programmes_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.network_programmes_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: network_programmes_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.network_programmes_id_seq OWNED BY public.network_programmes.id;


--
-- Name: networks; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.networks (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    description text,
    logo character varying(255),
    channel_number integer,
    enabled boolean DEFAULT true NOT NULL,
    schedule_type character varying(255) DEFAULT 'sequential'::character varying NOT NULL,
    loop_content boolean DEFAULT true NOT NULL,
    user_id bigint NOT NULL,
    media_server_integration_id bigint,
    schedule_generated_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    broadcast_enabled boolean DEFAULT false NOT NULL,
    output_format character varying(10) DEFAULT 'hls'::character varying NOT NULL,
    segment_duration smallint DEFAULT '6'::smallint NOT NULL,
    hls_list_size smallint DEFAULT '10'::smallint NOT NULL,
    video_bitrate integer,
    audio_bitrate smallint DEFAULT '192'::smallint NOT NULL,
    video_resolution character varying(20),
    broadcast_started_at timestamp(0) without time zone,
    broadcast_pid integer,
    uuid uuid,
    network_playlist_id bigint,
    broadcast_programme_id bigint,
    broadcast_initial_offset_seconds integer,
    broadcast_requested boolean DEFAULT false NOT NULL,
    broadcast_scheduled_start timestamp(0) without time zone,
    broadcast_schedule_enabled boolean DEFAULT false NOT NULL,
    broadcast_error text,
    schedule_window_days smallint DEFAULT '7'::smallint NOT NULL,
    auto_regenerate_schedule boolean DEFAULT true NOT NULL,
    broadcast_segment_sequence bigint DEFAULT '0'::bigint NOT NULL,
    broadcast_discontinuity_sequence integer DEFAULT 0 NOT NULL,
    transcode_mode character varying(20) DEFAULT 'local'::character varying NOT NULL,
    video_codec character varying(255),
    audio_codec character varying(255),
    transcode_preset character varying(255),
    hwaccel character varying(255),
    group_name character varying(255),
    manual_schedule_recurrence character varying(255),
    schedule_gap_seconds integer DEFAULT 0 NOT NULL,
    broadcast_fail_count integer DEFAULT 0 NOT NULL,
    broadcast_last_failed_at timestamp(0) without time zone,
    broadcast_last_exit_code smallint,
    broadcast_restart_locked boolean DEFAULT false NOT NULL,
    broadcast_transcode_session_id character varying(255),
    broadcast_boot_recovery_until timestamp(0) without time zone,
    broadcast_on_demand boolean DEFAULT false NOT NULL,
    broadcast_last_connection_at timestamp(0) without time zone,
    preferred_audio_track character varying(255),
    preferred_subtitle_track character varying(255)
);


--
-- Name: networks_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.networks_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: networks_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.networks_id_seq OWNED BY public.networks.id;


--
-- Name: notifications; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.notifications (
    id uuid NOT NULL,
    type character varying(255) NOT NULL,
    notifiable_type character varying(255) NOT NULL,
    notifiable_id bigint NOT NULL,
    data jsonb NOT NULL,
    read_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: password_reset_tokens; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.password_reset_tokens (
    email character varying(255) NOT NULL,
    token character varying(255) NOT NULL,
    created_at timestamp(0) without time zone
);


--
-- Name: personal_access_tokens; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.personal_access_tokens (
    id bigint NOT NULL,
    tokenable_type character varying(255) NOT NULL,
    tokenable_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    token character varying(64) NOT NULL,
    abilities text,
    last_used_at timestamp(0) without time zone,
    expires_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: personal_access_tokens_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.personal_access_tokens_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: personal_access_tokens_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.personal_access_tokens_id_seq OWNED BY public.personal_access_tokens.id;


--
-- Name: playlist_aliases; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_aliases (
    id bigint NOT NULL,
    playlist_id bigint,
    custom_playlist_id bigint,
    user_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    uuid character varying(36) NOT NULL,
    xtream_config jsonb,
    priority integer DEFAULT 0 NOT NULL,
    username character varying(255),
    password character varying(255),
    description text,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    short_urls_enabled boolean DEFAULT false NOT NULL,
    short_urls json,
    user_agent text DEFAULT 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36'::text NOT NULL,
    enable_proxy boolean DEFAULT false NOT NULL,
    proxy_options jsonb,
    streams integer DEFAULT 0 NOT NULL,
    available_streams integer DEFAULT 0 NOT NULL,
    enable_logo_proxy boolean DEFAULT false NOT NULL,
    stream_profile_id bigint,
    custom_headers jsonb,
    vod_stream_profile_id bigint,
    strict_live_ts boolean DEFAULT false,
    expires_at timestamp(0) without time zone,
    xtream_status json,
    use_sticky_session boolean DEFAULT false,
    group_filter jsonb,
    inherit_dns_failover boolean DEFAULT true NOT NULL,
    merged_playlist_id bigint,
    hdhr_enabled boolean DEFAULT true NOT NULL,
    m3u_enabled boolean DEFAULT true NOT NULL,
    xapi_enabled boolean DEFAULT true NOT NULL,
    xmltv_enabled boolean DEFAULT true NOT NULL,
    default_auth_mode character varying(255) DEFAULT 'uuid'::character varying NOT NULL,
    default_auth_password character varying(255),
    internal_auth_secret character varying(255),
    m3u_url_template text
);


--
-- Name: playlist_aliases_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_aliases_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_aliases_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_aliases_id_seq OWNED BY public.playlist_aliases.id;


--
-- Name: playlist_auth_watch_history_integration; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_auth_watch_history_integration (
    id bigint NOT NULL,
    playlist_auth_id bigint CONSTRAINT playlist_auth_watch_history_integrati_playlist_auth_id_not_null NOT NULL,
    watch_history_integration_id bigint CONSTRAINT playlist_auth_watch_history_watch_history_integration__not_null NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: playlist_auth_watch_history_integration_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_auth_watch_history_integration_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_auth_watch_history_integration_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_auth_watch_history_integration_id_seq OWNED BY public.playlist_auth_watch_history_integration.id;


--
-- Name: playlist_auths; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_auths (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    user_id bigint NOT NULL,
    username character varying(255) NOT NULL,
    password character varying(255) NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    expires_at timestamp(0) without time zone,
    dvr_enabled boolean DEFAULT false NOT NULL,
    dvr_max_concurrent_recordings smallint,
    dvr_storage_quota_gb integer,
    max_connections integer,
    stop_oldest_on_limit boolean,
    auto_approve_requests boolean DEFAULT false NOT NULL,
    request_enabled boolean DEFAULT false NOT NULL,
    aiostreams_enabled boolean DEFAULT false NOT NULL,
    proxy_enabled boolean DEFAULT false NOT NULL,
    proxy_profile_access character varying(255) DEFAULT 'all'::character varying NOT NULL,
    proxy_stream_profile_ids json,
    library_publishing_enabled boolean DEFAULT false NOT NULL,
    tv_client_profile_id bigint
);


--
-- Name: playlist_auths_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_auths_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_auths_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_auths_id_seq OWNED BY public.playlist_auths.id;


--
-- Name: playlist_profiles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_profiles (
    id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    user_id bigint NOT NULL,
    name character varying(255),
    username character varying(255) NOT NULL,
    password character varying(255) NOT NULL,
    max_streams integer DEFAULT 1 NOT NULL,
    priority integer DEFAULT 0 NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    is_primary boolean DEFAULT false NOT NULL,
    provider_info jsonb,
    provider_info_updated_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    url character varying(255)
);


--
-- Name: playlist_profiles_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_profiles_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_profiles_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_profiles_id_seq OWNED BY public.playlist_profiles.id;


--
-- Name: playlist_request_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_request_settings (
    id bigint NOT NULL,
    playlist_id bigint,
    user_id bigint NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    custom_playlist_id bigint,
    merged_playlist_id bigint
);


--
-- Name: playlist_request_settings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_request_settings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_request_settings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_request_settings_id_seq OWNED BY public.playlist_request_settings.id;


--
-- Name: playlist_sync_status_logs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_sync_status_logs (
    id bigint NOT NULL,
    name text NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    playlist_sync_status_id bigint NOT NULL,
    type character varying(255) DEFAULT 'unknown'::character varying NOT NULL,
    status character varying(255) DEFAULT 'unknown'::character varying NOT NULL,
    meta jsonb NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    content_type character varying(255),
    CONSTRAINT playlist_sync_status_logs_status_check CHECK (((status)::text = ANY (ARRAY[('added'::character varying)::text, ('removed'::character varying)::text, ('unknown'::character varying)::text])))
);


--
-- Name: playlist_sync_status_logs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_sync_status_logs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_sync_status_logs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_sync_status_logs_id_seq OWNED BY public.playlist_sync_status_logs.id;


--
-- Name: playlist_sync_statuses; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_sync_statuses (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    sync_stats jsonb
);


--
-- Name: playlist_sync_statuses_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_sync_statuses_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_sync_statuses_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_sync_statuses_id_seq OWNED BY public.playlist_sync_statuses.id;


--
-- Name: playlist_viewers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlist_viewers (
    id bigint NOT NULL,
    ulid character(26) NOT NULL,
    name character varying(255) NOT NULL,
    is_admin boolean DEFAULT false NOT NULL,
    viewerable_type character varying(255) NOT NULL,
    viewerable_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    playlist_auth_id bigint
);


--
-- Name: playlist_viewers_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlist_viewers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlist_viewers_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlist_viewers_id_seq OWNED BY public.playlist_viewers.id;


--
-- Name: playlists; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.playlists (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    uuid character varying(36) NOT NULL,
    url character varying(255),
    status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    prefix character varying(255),
    channels integer DEFAULT 0 NOT NULL,
    synced timestamp(0) without time zone,
    errors text,
    user_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    sync_time double precision,
    auto_sync boolean DEFAULT true NOT NULL,
    progress double precision DEFAULT '100'::double precision NOT NULL,
    sync_interval character varying(255) DEFAULT '24hr'::character varying NOT NULL,
    import_prefs jsonb,
    groups text,
    enable_channels boolean DEFAULT false NOT NULL,
    uploads text,
    xtream boolean DEFAULT false NOT NULL,
    xtream_config jsonb,
    user_agent text,
    disable_ssl_verification boolean DEFAULT false NOT NULL,
    auto_channel_increment boolean DEFAULT false NOT NULL,
    channel_start integer DEFAULT 1 NOT NULL,
    xtream_status jsonb,
    auto_sort boolean DEFAULT false NOT NULL,
    enable_proxy boolean DEFAULT false NOT NULL,
    streams integer DEFAULT 1 NOT NULL,
    id_channel_by character varying(255) DEFAULT 'stream_id'::character varying NOT NULL,
    dummy_epg boolean DEFAULT false NOT NULL,
    dummy_epg_length character varying(255),
    short_urls_enabled boolean DEFAULT false NOT NULL,
    short_urls jsonb,
    dummy_epg_category boolean DEFAULT false NOT NULL,
    series_progress double precision DEFAULT '100'::double precision NOT NULL,
    proxy_options jsonb,
    available_streams integer DEFAULT 0 NOT NULL,
    backup_before_sync boolean DEFAULT false NOT NULL,
    sync_logs_enabled boolean DEFAULT true NOT NULL,
    server_timezone character varying(255),
    include_series_in_m3u boolean DEFAULT false,
    auto_fetch_series_metadata boolean DEFAULT false,
    enable_logo_proxy boolean DEFAULT false NOT NULL,
    auto_fetch_vod_metadata boolean DEFAULT false NOT NULL,
    auto_sync_vod_stream_files boolean DEFAULT false NOT NULL,
    auto_merge_channels_enabled boolean DEFAULT false NOT NULL,
    auto_merge_deactivate_failover boolean DEFAULT false NOT NULL,
    auto_merge_config jsonb,
    source_type character varying(255),
    stream_profile_id bigint,
    custom_headers jsonb,
    vod_stream_profile_id bigint,
    include_vod_in_m3u boolean DEFAULT true,
    strict_live_ts boolean DEFAULT false,
    vod_progress double precision DEFAULT '100'::double precision NOT NULL,
    processing jsonb DEFAULT '{"vod_processing": false, "live_processing": false, "series_processing": false}'::jsonb NOT NULL,
    profiles_enabled boolean DEFAULT false NOT NULL,
    include_networks_in_m3u boolean DEFAULT false NOT NULL,
    is_network_playlist boolean DEFAULT false NOT NULL,
    enable_series boolean DEFAULT false NOT NULL,
    use_sticky_session boolean DEFAULT false,
    auto_retry_503_count smallint DEFAULT '0'::smallint NOT NULL,
    auto_retry_503_last_at timestamp(0) without time zone,
    auto_sync_series_stream_files boolean DEFAULT false NOT NULL,
    bypass_provider_limits boolean DEFAULT false NOT NULL,
    enable_provider_affinity boolean DEFAULT false NOT NULL,
    find_replace_rules jsonb,
    disable_catchup boolean DEFAULT false NOT NULL,
    sort_alpha_config jsonb,
    enable_vod_channels boolean DEFAULT false NOT NULL,
    xtream_fallback_urls jsonb,
    auto_probe_streams boolean DEFAULT false NOT NULL,
    probe_use_batching boolean DEFAULT false NOT NULL,
    probe_timeout smallint DEFAULT '15'::smallint NOT NULL,
    auto_sync_to_custom_config jsonb,
    auto_probe_vod_streams boolean DEFAULT false NOT NULL,
    disable_m3u_xtream_format boolean DEFAULT false NOT NULL,
    auto_probe_streams_only_unprobed boolean DEFAULT true NOT NULL,
    auto_probe_streams_include_disabled boolean DEFAULT false NOT NULL,
    auto_probe_vod_streams_only_unprobed boolean DEFAULT true NOT NULL,
    auto_probe_vod_streams_include_disabled boolean DEFAULT false NOT NULL,
    auto_sort_groups boolean DEFAULT false NOT NULL,
    output_tvg_type boolean DEFAULT false NOT NULL,
    dummy_epg_fallback_order json,
    aiostreams_integration_id bigint,
    channel_enable_rules jsonb,
    url_find_replace_rules jsonb,
    force_channel_numbering boolean DEFAULT false NOT NULL,
    dynamic_groups_config jsonb,
    reclassify_vod_groups_to_tmdb_genres boolean DEFAULT false CONSTRAINT playlists_reclassify_groups_to_tmdb_genres_not_null NOT NULL,
    reclassify_series_categories_to_tmdb_genres boolean DEFAULT false NOT NULL,
    dummy_epg_days smallint DEFAULT '5'::smallint NOT NULL,
    hdhr_enabled boolean DEFAULT true NOT NULL,
    m3u_enabled boolean DEFAULT true NOT NULL,
    xapi_enabled boolean DEFAULT true NOT NULL,
    xmltv_enabled boolean DEFAULT true NOT NULL,
    share_cache_across_playlists boolean DEFAULT false NOT NULL,
    cache_retention_mode character varying(255),
    sort_by_channel_number boolean DEFAULT false NOT NULL,
    auto_resync_on_failure boolean DEFAULT true NOT NULL,
    auto_resync_retries smallint DEFAULT '3'::smallint NOT NULL,
    resync_attempt smallint DEFAULT '0'::smallint NOT NULL,
    prefer_media_server_sources boolean DEFAULT false NOT NULL,
    auto_probe_vod_streams_retry_failed_days smallint DEFAULT '7'::smallint NOT NULL,
    auto_probe_vod_streams_failure_threshold smallint DEFAULT '80'::smallint NOT NULL,
    auto_probe_series_scope character varying(255) DEFAULT 'all'::character varying NOT NULL,
    default_auth_mode character varying(255) DEFAULT 'uuid'::character varying NOT NULL,
    default_auth_password character varying(255),
    internal_auth_secret character varying(255),
    auto_sort_categories boolean DEFAULT false NOT NULL,
    preserve_series_metadata boolean DEFAULT false NOT NULL,
    preserve_vod_metadata boolean DEFAULT false NOT NULL,
    profiles_redirect boolean DEFAULT false NOT NULL,
    profiles_redirect_poll_provider boolean DEFAULT true NOT NULL,
    profiles_redirect_cache_seconds integer DEFAULT 10 NOT NULL,
    profiles_redirect_hold_seconds integer DEFAULT 3600 NOT NULL,
    cache_prefetch_episodes smallint DEFAULT '0'::smallint NOT NULL,
    cache_prefetch_keep_days smallint DEFAULT '3'::smallint NOT NULL,
    CONSTRAINT playlists_id_channel_by_check CHECK (((id_channel_by)::text = ANY (ARRAY[('stream_id'::character varying)::text, ('channel_id'::character varying)::text, ('name'::character varying)::text, ('title'::character varying)::text, ('number'::character varying)::text]))),
    CONSTRAINT playlists_status_check CHECK (((status)::text = ANY (ARRAY[('pending'::character varying)::text, ('processing'::character varying)::text, ('completed'::character varying)::text, ('failed'::character varying)::text])))
);


--
-- Name: COLUMN playlists.source_type; Type: COMMENT; Schema: public; Owner: -
--

COMMENT ON COLUMN public.playlists.source_type IS 'Source type: xtream, emby (Emby/Jellyfin compatible), m3u, local';


--
-- Name: playlists_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.playlists_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: playlists_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.playlists_id_seq OWNED BY public.playlists.id;


--
-- Name: plugin_install_reviews; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.plugin_install_reviews (
    id bigint NOT NULL,
    plugin_id character varying(255),
    plugin_name character varying(255),
    plugin_version character varying(255),
    api_version character varying(255),
    source_type character varying(255) NOT NULL,
    source_path text,
    archive_filename character varying(255),
    archive_path text,
    staging_path text,
    extracted_path text,
    installed_path text,
    status character varying(255) DEFAULT 'staged'::character varying NOT NULL,
    validation_status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    validation_errors json,
    scan_status character varying(255) DEFAULT 'pending'::character varying NOT NULL,
    scan_summary text,
    scan_details json,
    capabilities json,
    hooks json,
    permissions json,
    schema_definition json,
    data_ownership json,
    integrity_hashes json,
    manifest_snapshot json,
    review_notes text,
    extension_plugin_id bigint,
    created_by_user_id bigint,
    approved_by_user_id bigint,
    rejected_by_user_id bigint,
    scanned_at timestamp(0) without time zone,
    approved_at timestamp(0) without time zone,
    rejected_at timestamp(0) without time zone,
    installed_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    source_origin text,
    source_metadata json,
    expected_archive_sha256 character varying(64),
    archive_sha256 character varying(64)
);


--
-- Name: plugin_install_reviews_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.plugin_install_reviews_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: plugin_install_reviews_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.plugin_install_reviews_id_seq OWNED BY public.plugin_install_reviews.id;


--
-- Name: plugin_youtubearr_channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.plugin_youtubearr_channels (
    id bigint NOT NULL,
    extension_plugin_id bigint NOT NULL,
    handle character varying(255) NOT NULL,
    base_number integer,
    title_filter character varying(255),
    enabled boolean DEFAULT true NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: plugin_youtubearr_channels_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.plugin_youtubearr_channels_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: plugin_youtubearr_channels_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.plugin_youtubearr_channels_id_seq OWNED BY public.plugin_youtubearr_channels.id;


--
-- Name: post_process_logs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.post_process_logs (
    id bigint NOT NULL,
    post_process_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    type character varying(255) NOT NULL,
    status character varying(255) NOT NULL,
    message text,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: post_process_logs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.post_process_logs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: post_process_logs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.post_process_logs_id_seq OWNED BY public.post_process_logs.id;


--
-- Name: post_processes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.post_processes (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    user_id bigint NOT NULL,
    event character varying(255) NOT NULL,
    metadata jsonb NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    conditions json
);


--
-- Name: post_processes_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.post_processes_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: post_processes_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.post_processes_id_seq OWNED BY public.post_processes.id;


--
-- Name: processables; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.processables (
    id bigint NOT NULL,
    post_process_id bigint NOT NULL,
    processable_type character varying(255) NOT NULL,
    processable_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: processables_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.processables_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: processables_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.processables_id_seq OWNED BY public.processables.id;


--
-- Name: provider_migration_plan_rows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.provider_migration_plan_rows (
    id bigint NOT NULL,
    session_key uuid NOT NULL,
    user_id bigint NOT NULL,
    source_playlist_id bigint NOT NULL,
    target_playlist_id bigint NOT NULL,
    source_channel_id bigint NOT NULL,
    source_name character varying(255),
    source_stream_id character varying(255),
    source_group character varying(255),
    suggested_target_channel_id bigint,
    matched_target_channel_id bigint,
    matched_target_name character varying(255),
    matched_target_stream_id character varying(255),
    match_pass character varying(255),
    bucket character varying(255) DEFAULT 'unmatched'::character varying NOT NULL,
    candidate_target_channel_ids json,
    include boolean DEFAULT true NOT NULL,
    epg_channel_id bigint,
    epg_status character varying(255) DEFAULT 'none'::character varying NOT NULL,
    epg_confirmed boolean DEFAULT false NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    custom_playlist_names json
);


--
-- Name: provider_migration_plan_rows_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.provider_migration_plan_rows_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: provider_migration_plan_rows_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.provider_migration_plan_rows_id_seq OWNED BY public.provider_migration_plan_rows.id;


--
-- Name: push_device_tokens; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.push_device_tokens (
    id bigint NOT NULL,
    notifiable_type character varying(255) NOT NULL,
    notifiable_id bigint NOT NULL,
    token character varying(255) NOT NULL,
    platform character varying(255) NOT NULL,
    last_seen_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    playlist_auth_id bigint,
    device_id character varying(255),
    device_name character varying(255)
);


--
-- Name: push_device_tokens_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.push_device_tokens_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: push_device_tokens_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.push_device_tokens_id_seq OWNED BY public.push_device_tokens.id;


--
-- Name: queue_monitor; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.queue_monitor (
    id bigint NOT NULL,
    job_id character varying(255) NOT NULL,
    name character varying(255),
    queue character varying(255),
    batch_id character varying(255),
    batch_name character varying(255),
    started_at timestamp(0) without time zone,
    finished_at timestamp(0) without time zone,
    failed boolean DEFAULT false NOT NULL,
    attempt smallint DEFAULT '0'::smallint NOT NULL,
    progress smallint DEFAULT '0'::smallint NOT NULL,
    exception_message text,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: queue_monitor_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.queue_monitor_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: queue_monitor_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.queue_monitor_id_seq OWNED BY public.queue_monitor.id;


--
-- Name: rust_failed_jobs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.rust_failed_jobs (
    id bigint NOT NULL,
    job_id character varying(36) NOT NULL,
    connection character varying(255) NOT NULL,
    queue character varying(255) NOT NULL,
    payload text NOT NULL,
    error text NOT NULL,
    failed_at timestamp(0) without time zone NOT NULL
);


--
-- Name: rust_failed_jobs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.rust_failed_jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: rust_failed_jobs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.rust_failed_jobs_id_seq OWNED BY public.rust_failed_jobs.id;


--
-- Name: seasons; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.seasons (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    new boolean DEFAULT true NOT NULL,
    source_season_id bigint,
    import_batch_no character varying(255) NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    category_id bigint,
    series_id bigint NOT NULL,
    season_number integer,
    episode_count integer,
    cover character varying(255),
    cover_big character varying(255),
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    metadata jsonb,
    is_custom boolean DEFAULT false NOT NULL
);


--
-- Name: seasons_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.seasons_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: seasons_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.seasons_id_seq OWNED BY public.seasons.id;


--
-- Name: series; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.series (
    id bigint NOT NULL,
    name text NOT NULL,
    new boolean DEFAULT true NOT NULL,
    source_category_id integer,
    import_batch_no character varying(255) NOT NULL,
    user_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    category_id bigint,
    cover text,
    plot text,
    genre text,
    release_date character varying(255),
    "cast" text,
    director text,
    rating character varying(255),
    rating_5based double precision,
    backdrop_path jsonb,
    youtube_trailer character varying(255),
    enabled boolean DEFAULT false NOT NULL,
    metadata jsonb,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    source_series_id bigint,
    sort numeric(12,4),
    sync_settings jsonb,
    sync_location character varying(255),
    last_metadata_fetch timestamp(0) without time zone,
    tmdb_id character varying(255),
    tvdb_id character varying(255),
    imdb_id character varying(255),
    stream_file_setting_id bigint,
    last_modified timestamp(0) without time zone,
    is_custom boolean DEFAULT false NOT NULL,
    aio_integration_id bigint,
    aio_item_id character varying(255),
    aio_type character varying(255),
    aio_resolution_status character varying(255),
    aio_last_resolved_at timestamp(0) without time zone,
    aio_match_profile_id bigint
);


--
-- Name: series_custom_playlist; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.series_custom_playlist (
    series_id bigint NOT NULL,
    custom_playlist_id bigint NOT NULL,
    sort double precision,
    auto_synced_playlist_id bigint
);


--
-- Name: series_failovers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.series_failovers (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    series_id bigint NOT NULL,
    series_failover_id bigint NOT NULL,
    sort integer DEFAULT 0,
    metadata jsonb,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: series_failovers_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.series_failovers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: series_failovers_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.series_failovers_id_seq OWNED BY public.series_failovers.id;


--
-- Name: series_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.series_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: series_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.series_id_seq OWNED BY public.series.id;


--
-- Name: sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.sessions (
    id character varying(255) NOT NULL,
    user_id bigint,
    ip_address character varying(45),
    user_agent text,
    payload text NOT NULL,
    last_activity integer NOT NULL
);


--
-- Name: settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.settings (
    id bigint NOT NULL,
    "group" character varying(255) NOT NULL,
    name character varying(255) NOT NULL,
    locked boolean DEFAULT false NOT NULL,
    payload json NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: settings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.settings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: settings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.settings_id_seq OWNED BY public.settings.id;


--
-- Name: shared_stream_clients; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.shared_stream_clients (
    id bigint NOT NULL,
    stream_id character varying(255) NOT NULL,
    client_id character varying(255) NOT NULL,
    ip_address character varying(45) NOT NULL,
    user_agent character varying(512),
    connected_at timestamp(0) without time zone NOT NULL,
    last_activity_at timestamp(0) without time zone NOT NULL,
    bytes_received bigint DEFAULT '0'::bigint NOT NULL,
    status character varying(255) DEFAULT 'connected'::character varying NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    CONSTRAINT shared_stream_clients_status_check CHECK (((status)::text = ANY (ARRAY[('connected'::character varying)::text, ('disconnected'::character varying)::text])))
);


--
-- Name: shared_stream_clients_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.shared_stream_clients_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: shared_stream_clients_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.shared_stream_clients_id_seq OWNED BY public.shared_stream_clients.id;


--
-- Name: shared_stream_stats; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.shared_stream_stats (
    id bigint NOT NULL,
    stream_id character varying(255) NOT NULL,
    recorded_at timestamp(0) without time zone NOT NULL,
    client_count integer NOT NULL,
    bandwidth_kbps integer NOT NULL,
    buffer_size bigint NOT NULL,
    performance_metrics jsonb,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: shared_stream_stats_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.shared_stream_stats_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: shared_stream_stats_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.shared_stream_stats_id_seq OWNED BY public.shared_stream_stats.id;


--
-- Name: shared_streams; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.shared_streams (
    id bigint NOT NULL,
    stream_id character varying(255) NOT NULL,
    source_url character varying(2048) NOT NULL,
    status character varying(255) DEFAULT 'starting'::character varying NOT NULL,
    process_id integer,
    buffer_path character varying(255),
    buffer_size bigint DEFAULT '0'::bigint NOT NULL,
    client_count integer DEFAULT 0 NOT NULL,
    last_client_activity timestamp(0) without time zone,
    stream_info jsonb,
    ffmpeg_options jsonb,
    bytes_transferred bigint DEFAULT '0'::bigint NOT NULL,
    bandwidth_kbps integer DEFAULT 0 NOT NULL,
    health_check_at timestamp(0) without time zone,
    health_status character varying(255) DEFAULT 'unknown'::character varying NOT NULL,
    started_at timestamp(0) without time zone,
    stopped_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    error_message text,
    format character varying(255) DEFAULT 'ts'::character varying NOT NULL,
    CONSTRAINT shared_streams_format_check CHECK (((format)::text = ANY (ARRAY[('ts'::character varying)::text, ('hls'::character varying)::text, ('mkv'::character varying)::text, ('mp4'::character varying)::text]))),
    CONSTRAINT shared_streams_status_check CHECK (((status)::text = ANY (ARRAY[('starting'::character varying)::text, ('active'::character varying)::text, ('stopping'::character varying)::text, ('stopped'::character varying)::text, ('error'::character varying)::text])))
);


--
-- Name: shared_streams_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.shared_streams_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: shared_streams_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.shared_streams_id_seq OWNED BY public.shared_streams.id;


--
-- Name: short_url_visits; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.short_url_visits (
    id bigint NOT NULL,
    short_url_id bigint NOT NULL,
    ip_address character varying(255),
    operating_system character varying(255),
    operating_system_version character varying(255),
    browser character varying(255),
    browser_version character varying(255),
    visited_at timestamp(0) without time zone NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    referer_url character varying(255),
    device_type character varying(255)
);


--
-- Name: short_url_visits_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.short_url_visits_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: short_url_visits_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.short_url_visits_id_seq OWNED BY public.short_url_visits.id;


--
-- Name: short_urls; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.short_urls (
    id bigint NOT NULL,
    destination_url text NOT NULL,
    url_key character varying(255) NOT NULL,
    default_short_url character varying(255) NOT NULL,
    single_use boolean NOT NULL,
    track_visits boolean NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    redirect_status_code integer DEFAULT 301 NOT NULL,
    track_ip_address boolean DEFAULT false NOT NULL,
    track_operating_system boolean DEFAULT false NOT NULL,
    track_operating_system_version boolean DEFAULT false NOT NULL,
    track_browser boolean DEFAULT false NOT NULL,
    track_browser_version boolean DEFAULT false NOT NULL,
    track_referer_url boolean DEFAULT false NOT NULL,
    track_device_type boolean DEFAULT false NOT NULL,
    activated_at timestamp(0) without time zone DEFAULT '2025-06-09 16:53:01'::timestamp without time zone,
    deactivated_at timestamp(0) without time zone,
    forward_query_params boolean DEFAULT false NOT NULL
);


--
-- Name: short_urls_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.short_urls_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: short_urls_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.short_urls_id_seq OWNED BY public.short_urls.id;


--
-- Name: source_categories; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_categories (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    source_category_id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: source_categories_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.source_categories_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: source_categories_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.source_categories_id_seq OWNED BY public.source_categories.id;


--
-- Name: source_groups; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_groups (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    playlist_id bigint NOT NULL,
    type character varying(255) DEFAULT 'live'::character varying NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    source_group_id bigint
);


--
-- Name: source_groups_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.source_groups_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: source_groups_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.source_groups_id_seq OWNED BY public.source_groups.id;


--
-- Name: stream_file_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.stream_file_settings (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    description character varying(255),
    type character varying(255) NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    location character varying(255),
    path_structure json,
    filename_metadata json,
    tmdb_id_format character varying(255) DEFAULT 'square'::character varying NOT NULL,
    clean_special_chars boolean DEFAULT true NOT NULL,
    remove_consecutive_chars boolean DEFAULT true NOT NULL,
    replace_char character varying(255) DEFAULT 'space'::character varying NOT NULL,
    name_filter_enabled boolean DEFAULT false NOT NULL,
    name_filter_patterns json,
    generate_nfo boolean DEFAULT false NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    refresh_media_server boolean DEFAULT false NOT NULL,
    media_server_integration_id bigint,
    refresh_delay_seconds integer DEFAULT 5 NOT NULL,
    tmdb_id_apply_to character varying(255) DEFAULT 'episodes'::character varying NOT NULL,
    folder_metadata jsonb,
    url_type character varying(255) DEFAULT 'proxy'::character varying NOT NULL,
    movie_format character varying(255),
    episode_format character varying(255),
    version_detection_pattern character varying(255),
    group_versions boolean DEFAULT true NOT NULL,
    use_stream_stats boolean DEFAULT true NOT NULL,
    trash_guide_naming_enabled boolean DEFAULT false NOT NULL,
    trash_movie_components json,
    trash_episode_components json
);


--
-- Name: stream_file_settings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.stream_file_settings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: stream_file_settings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.stream_file_settings_id_seq OWNED BY public.stream_file_settings.id;


--
-- Name: stream_profiles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.stream_profiles (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    description character varying(255),
    args text,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    format character varying(255) DEFAULT 'ts'::character varying NOT NULL,
    backend character varying(255) DEFAULT 'ffmpeg'::character varying NOT NULL,
    cookies_path text,
    rules jsonb,
    else_stream_profile_id bigint,
    max_connections smallint
);


--
-- Name: stream_profiles_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.stream_profiles_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: stream_profiles_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.stream_profiles_id_seq OWNED BY public.stream_profiles.id;


--
-- Name: stream_watch_sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.stream_watch_sessions (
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
);


--
-- Name: stream_watch_sessions_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.stream_watch_sessions_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: stream_watch_sessions_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.stream_watch_sessions_id_seq OWNED BY public.stream_watch_sessions.id;


--
-- Name: strm_file_mappings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.strm_file_mappings (
    id bigint NOT NULL,
    syncable_type character varying(255) NOT NULL,
    syncable_id bigint NOT NULL,
    sync_location text NOT NULL,
    current_path text NOT NULL,
    current_url text,
    path_options json,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    nfo_hash character varying(64)
);


--
-- Name: strm_file_mappings_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.strm_file_mappings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: strm_file_mappings_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.strm_file_mappings_id_seq OWNED BY public.strm_file_mappings.id;


--
-- Name: sync_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.sync_runs (
    id bigint NOT NULL,
    playlist_id bigint NOT NULL,
    user_id bigint,
    trigger character varying(64) DEFAULT 'full_sync'::character varying NOT NULL,
    status character varying(32) DEFAULT 'pending'::character varying NOT NULL,
    phases jsonb NOT NULL,
    phase_statuses jsonb NOT NULL,
    current_phase character varying(64),
    context jsonb NOT NULL,
    progress_message text,
    started_at timestamp(0) without time zone,
    finished_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: sync_runs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.sync_runs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: sync_runs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.sync_runs_id_seq OWNED BY public.sync_runs.id;


--
-- Name: table_column_preferences; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.table_column_preferences (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    table_key character varying(255) NOT NULL,
    value json NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: table_column_preferences_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.table_column_preferences_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: table_column_preferences_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.table_column_preferences_id_seq OWNED BY public.table_column_preferences.id;


--
-- Name: taggables; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.taggables (
    tag_id bigint NOT NULL,
    taggable_type character varying(255) NOT NULL,
    taggable_id bigint NOT NULL
);


--
-- Name: tags; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tags (
    id bigint NOT NULL,
    name json NOT NULL,
    slug json NOT NULL,
    type character varying(255),
    order_column integer,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: tags_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.tags_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: tags_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.tags_id_seq OWNED BY public.tags.id;


--
-- Name: test_bool; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.test_bool (
    id integer,
    val integer DEFAULT 0
);


--
-- Name: tv_client_profiles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tv_client_profiles (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    name character varying(255) NOT NULL,
    description character varying(255),
    is_default boolean DEFAULT false NOT NULL,
    settings json,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: tv_client_profiles_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.tv_client_profiles_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: tv_client_profiles_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.tv_client_profiles_id_seq OWNED BY public.tv_client_profiles.id;


--
-- Name: tv_device_logs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tv_device_logs (
    id bigint NOT NULL,
    tv_device_id bigint NOT NULL,
    app_version character varying(255),
    size_bytes integer NOT NULL,
    content text NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: tv_device_logs_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.tv_device_logs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: tv_device_logs_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.tv_device_logs_id_seq OWNED BY public.tv_device_logs.id;


--
-- Name: tv_devices; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tv_devices (
    id bigint NOT NULL,
    device_id character varying(255) NOT NULL,
    notifiable_type character varying(255),
    notifiable_id bigint,
    playlist_auth_id bigint,
    device_name character varying(255),
    platform character varying(255),
    app_version character varying(255),
    last_ip character varying(45),
    last_seen_at timestamp(0) without time zone,
    revoked_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: tv_devices_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.tv_devices_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: tv_devices_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.tv_devices_id_seq OWNED BY public.tv_devices.id;


--
-- Name: tv_home_screens; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tv_home_screens (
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
);


--
-- Name: tv_home_screens_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.tv_home_screens_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: tv_home_screens_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.tv_home_screens_id_seq OWNED BY public.tv_home_screens.id;


--
-- Name: tv_notification_reads; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tv_notification_reads (
    id bigint NOT NULL,
    tv_notification_id uuid NOT NULL,
    playlist_auth_id bigint NOT NULL,
    read_at timestamp(0) without time zone NOT NULL
);


--
-- Name: tv_notification_reads_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.tv_notification_reads_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: tv_notification_reads_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.tv_notification_reads_id_seq OWNED BY public.tv_notification_reads.id;


--
-- Name: tv_notifications; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.tv_notifications (
    id uuid NOT NULL,
    notifiable_type character varying(255) NOT NULL,
    notifiable_id bigint NOT NULL,
    channel character varying(255) DEFAULT 'general'::character varying NOT NULL,
    admin_only boolean DEFAULT false NOT NULL,
    status character varying(255) DEFAULT 'info'::character varying NOT NULL,
    title character varying(255) NOT NULL,
    body text,
    read_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    playlist_auth_id bigint,
    metadata json
);


--
-- Name: users; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.users (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    email character varying(255) NOT NULL,
    email_verified_at timestamp(0) without time zone,
    password character varying(255) NOT NULL,
    remember_token character varying(100),
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    avatar_url character varying(255),
    app_authentication_secret text,
    app_authentication_recovery_codes text,
    permissions jsonb,
    must_change_password boolean DEFAULT false NOT NULL,
    oidc_id character varying(255),
    is_admin boolean DEFAULT false NOT NULL,
    locale character varying(10),
    two_factor_secret text,
    two_factor_recovery_codes text,
    two_factor_confirmed_at timestamp(0) without time zone
);


--
-- Name: users_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.users_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: users_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.users_id_seq OWNED BY public.users.id;


--
-- Name: viewer_favorites; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.viewer_favorites (
    id bigint NOT NULL,
    playlist_viewer_id bigint NOT NULL,
    content_type character varying(255) NOT NULL,
    stream_id bigint,
    aio_item_id character varying(64),
    favorited_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    imdb_id character varying(20),
    tmdb_id character varying(20),
    aio_integration_id integer,
    title character varying(512),
    thumbnail_url text,
    item_type character varying(20),
    CONSTRAINT viewer_favorites_content_type_check CHECK (((content_type)::text = ANY ((ARRAY['live'::character varying, 'vod'::character varying, 'series'::character varying, 'aiostreams'::character varying])::text[])))
);


--
-- Name: viewer_favorites_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.viewer_favorites_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: viewer_favorites_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.viewer_favorites_id_seq OWNED BY public.viewer_favorites.id;


--
-- Name: viewer_sports_follows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.viewer_sports_follows (
    id bigint NOT NULL,
    playlist_viewer_id bigint NOT NULL,
    team_key character varying(120) NOT NULL,
    league_id character varying(80) NOT NULL,
    team_id character varying(40) NOT NULL,
    name character varying(255) NOT NULL,
    followed_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: viewer_sports_follows_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.viewer_sports_follows_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: viewer_sports_follows_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.viewer_sports_follows_id_seq OWNED BY public.viewer_sports_follows.id;


--
-- Name: viewer_watch_progress; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.viewer_watch_progress (
    id bigint NOT NULL,
    playlist_viewer_id bigint NOT NULL,
    content_type character varying(255) NOT NULL,
    stream_id bigint,
    series_id bigint,
    season_number smallint,
    position_seconds integer DEFAULT 0 NOT NULL,
    duration_seconds integer,
    completed boolean DEFAULT false NOT NULL,
    watch_count integer DEFAULT 1 NOT NULL,
    last_watched_at timestamp(0) without time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone,
    episode_number smallint,
    aio_item_id character varying(64),
    aio_integration_id integer,
    title character varying(512),
    thumbnail_url text,
    backdrop_url text,
    rating character varying(20),
    year character varying(10),
    plot text,
    episode_title character varying(512),
    tmdb_id bigint
);


--
-- Name: viewer_watch_progress_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.viewer_watch_progress_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: viewer_watch_progress_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.viewer_watch_progress_id_seq OWNED BY public.viewer_watch_progress.id;


--
-- Name: watch_history_integrations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.watch_history_integrations (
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
);


--
-- Name: watch_history_integrations_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.watch_history_integrations_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: watch_history_integrations_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.watch_history_integrations_id_seq OWNED BY public.watch_history_integrations.id;


--
-- Name: watch_history_sync_states; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.watch_history_sync_states (
    id bigint NOT NULL,
    watch_history_integration_id bigint NOT NULL,
    viewer_watch_progress_id bigint NOT NULL,
    completed boolean DEFAULT false NOT NULL,
    progress numeric(5,2) DEFAULT '0'::numeric NOT NULL,
    pushed_at timestamp(0) without time zone,
    created_at timestamp(0) without time zone,
    updated_at timestamp(0) without time zone
);


--
-- Name: watch_history_sync_states_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.watch_history_sync_states_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: watch_history_sync_states_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.watch_history_sync_states_id_seq OWNED BY public.watch_history_sync_states.id;


--
-- Name: aed_profiles id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.aed_profiles ALTER COLUMN id SET DEFAULT nextval('public.aed_profiles_id_seq'::regclass);


--
-- Name: aio_streams_match_profiles id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.aio_streams_match_profiles ALTER COLUMN id SET DEFAULT nextval('public.aio_streams_match_profiles_id_seq'::regclass);


--
-- Name: arr_cache_movies id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_cache_movies ALTER COLUMN id SET DEFAULT nextval('public.arr_cache_movies_id_seq'::regclass);


--
-- Name: arr_integrations id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_integrations ALTER COLUMN id SET DEFAULT nextval('public.arr_integrations_id_seq'::regclass);


--
-- Name: arr_queue_events id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_queue_events ALTER COLUMN id SET DEFAULT nextval('public.arr_queue_events_id_seq'::regclass);


--
-- Name: assets id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.assets ALTER COLUMN id SET DEFAULT nextval('public.assets_id_seq'::regclass);


--
-- Name: authenticatables id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authenticatables ALTER COLUMN id SET DEFAULT nextval('public.authenticatables_id_seq'::regclass);


--
-- Name: bouquet_playlist_alias id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquet_playlist_alias ALTER COLUMN id SET DEFAULT nextval('public.bouquet_playlist_alias_id_seq'::regclass);


--
-- Name: bouquets id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets ALTER COLUMN id SET DEFAULT nextval('public.bouquets_id_seq'::regclass);


--
-- Name: breezy_sessions id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.breezy_sessions ALTER COLUMN id SET DEFAULT nextval('public.breezy_sessions_id_seq'::regclass);


--
-- Name: cached_content_file_dynamic_groups id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_file_dynamic_groups ALTER COLUMN id SET DEFAULT nextval('public.cached_content_file_dynamic_groups_id_seq'::regclass);


--
-- Name: cached_content_files id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files ALTER COLUMN id SET DEFAULT nextval('public.cached_content_files_id_seq'::regclass);


--
-- Name: categories id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.categories ALTER COLUMN id SET DEFAULT nextval('public.categories_id_seq'::regclass);


--
-- Name: channel_failovers id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_failovers ALTER COLUMN id SET DEFAULT nextval('public.channel_failovers_id_seq'::regclass);


--
-- Name: channel_scrubber_log_channels id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_log_channels ALTER COLUMN id SET DEFAULT nextval('public.channel_scrubber_log_channels_id_seq'::regclass);


--
-- Name: channel_scrubber_logs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_logs ALTER COLUMN id SET DEFAULT nextval('public.channel_scrubber_logs_id_seq'::regclass);


--
-- Name: channel_scrubbers id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubbers ALTER COLUMN id SET DEFAULT nextval('public.channel_scrubbers_id_seq'::regclass);


--
-- Name: channels id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels ALTER COLUMN id SET DEFAULT nextval('public.channels_id_seq'::regclass);


--
-- Name: custom_playlists id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists ALTER COLUMN id SET DEFAULT nextval('public.custom_playlists_id_seq'::regclass);


--
-- Name: device_authorizations id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.device_authorizations ALTER COLUMN id SET DEFAULT nextval('public.device_authorizations_id_seq'::regclass);


--
-- Name: dvr_recording_rules id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules ALTER COLUMN id SET DEFAULT nextval('public.dvr_recording_rules_id_seq'::regclass);


--
-- Name: dvr_recordings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings ALTER COLUMN id SET DEFAULT nextval('public.dvr_recordings_id_seq'::regclass);


--
-- Name: dvr_settings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_settings ALTER COLUMN id SET DEFAULT nextval('public.dvr_settings_id_seq'::regclass);


--
-- Name: dynamic_group_item_snapshots id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_item_snapshots ALTER COLUMN id SET DEFAULT nextval('public.dynamic_group_item_snapshots_id_seq'::regclass);


--
-- Name: dynamic_group_items id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_items ALTER COLUMN id SET DEFAULT nextval('public.dynamic_group_items_id_seq'::regclass);


--
-- Name: dynamic_groups id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_groups ALTER COLUMN id SET DEFAULT nextval('public.dynamic_groups_id_seq'::regclass);


--
-- Name: emby_library_mappings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.emby_library_mappings ALTER COLUMN id SET DEFAULT nextval('public.emby_library_mappings_id_seq'::regclass);


--
-- Name: epg_channels id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_channels ALTER COLUMN id SET DEFAULT nextval('public.epg_channels_id_seq'::regclass);


--
-- Name: epg_map_candidates id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_map_candidates ALTER COLUMN id SET DEFAULT nextval('public.epg_map_candidates_id_seq'::regclass);


--
-- Name: epg_maps id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_maps ALTER COLUMN id SET DEFAULT nextval('public.epg_maps_id_seq'::regclass);


--
-- Name: epg_programmes id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_programmes ALTER COLUMN id SET DEFAULT nextval('public.epg_programmes_id_seq'::regclass);


--
-- Name: epgs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epgs ALTER COLUMN id SET DEFAULT nextval('public.epgs_id_seq'::regclass);


--
-- Name: episode_failovers id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episode_failovers ALTER COLUMN id SET DEFAULT nextval('public.episode_failovers_id_seq'::regclass);


--
-- Name: episodes id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes ALTER COLUMN id SET DEFAULT nextval('public.episodes_id_seq'::regclass);


--
-- Name: exports id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.exports ALTER COLUMN id SET DEFAULT nextval('public.exports_id_seq'::regclass);


--
-- Name: extension_plugin_run_logs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_run_logs ALTER COLUMN id SET DEFAULT nextval('public.extension_plugin_run_logs_id_seq'::regclass);


--
-- Name: extension_plugin_runs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_runs ALTER COLUMN id SET DEFAULT nextval('public.extension_plugin_runs_id_seq'::regclass);


--
-- Name: extension_plugins id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugins ALTER COLUMN id SET DEFAULT nextval('public.extension_plugins_id_seq'::regclass);


--
-- Name: failed_import_rows id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.failed_import_rows ALTER COLUMN id SET DEFAULT nextval('public.failed_import_rows_id_seq'::regclass);


--
-- Name: failed_jobs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.failed_jobs ALTER COLUMN id SET DEFAULT nextval('public.failed_jobs_id_seq'::regclass);


--
-- Name: groups id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups ALTER COLUMN id SET DEFAULT nextval('public.groups_id_seq'::regclass);


--
-- Name: imports id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.imports ALTER COLUMN id SET DEFAULT nextval('public.imports_id_seq'::regclass);


--
-- Name: jobs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.jobs ALTER COLUMN id SET DEFAULT nextval('public.jobs_id_seq'::regclass);


--
-- Name: media_requests id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_requests ALTER COLUMN id SET DEFAULT nextval('public.media_requests_id_seq'::regclass);


--
-- Name: media_server_integrations id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_server_integrations ALTER COLUMN id SET DEFAULT nextval('public.media_server_integrations_id_seq'::regclass);


--
-- Name: media_source_matches id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches ALTER COLUMN id SET DEFAULT nextval('public.media_source_matches_id_seq'::regclass);


--
-- Name: merged_playlists id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists ALTER COLUMN id SET DEFAULT nextval('public.merged_playlists_id_seq'::regclass);


--
-- Name: migrations id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.migrations ALTER COLUMN id SET DEFAULT nextval('public.migrations_id_seq'::regclass);


--
-- Name: network_content id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_content ALTER COLUMN id SET DEFAULT nextval('public.network_content_id_seq'::regclass);


--
-- Name: network_programmes id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_programmes ALTER COLUMN id SET DEFAULT nextval('public.network_programmes_id_seq'::regclass);


--
-- Name: networks id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.networks ALTER COLUMN id SET DEFAULT nextval('public.networks_id_seq'::regclass);


--
-- Name: personal_access_tokens id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.personal_access_tokens ALTER COLUMN id SET DEFAULT nextval('public.personal_access_tokens_id_seq'::regclass);


--
-- Name: playlist_aliases id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases ALTER COLUMN id SET DEFAULT nextval('public.playlist_aliases_id_seq'::regclass);


--
-- Name: playlist_auth_watch_history_integration id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auth_watch_history_integration ALTER COLUMN id SET DEFAULT nextval('public.playlist_auth_watch_history_integration_id_seq'::regclass);


--
-- Name: playlist_auths id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auths ALTER COLUMN id SET DEFAULT nextval('public.playlist_auths_id_seq'::regclass);


--
-- Name: playlist_profiles id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_profiles ALTER COLUMN id SET DEFAULT nextval('public.playlist_profiles_id_seq'::regclass);


--
-- Name: playlist_request_settings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings ALTER COLUMN id SET DEFAULT nextval('public.playlist_request_settings_id_seq'::regclass);


--
-- Name: playlist_sync_status_logs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_status_logs ALTER COLUMN id SET DEFAULT nextval('public.playlist_sync_status_logs_id_seq'::regclass);


--
-- Name: playlist_sync_statuses id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_statuses ALTER COLUMN id SET DEFAULT nextval('public.playlist_sync_statuses_id_seq'::regclass);


--
-- Name: playlist_viewers id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_viewers ALTER COLUMN id SET DEFAULT nextval('public.playlist_viewers_id_seq'::regclass);


--
-- Name: playlists id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists ALTER COLUMN id SET DEFAULT nextval('public.playlists_id_seq'::regclass);


--
-- Name: plugin_install_reviews id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_install_reviews ALTER COLUMN id SET DEFAULT nextval('public.plugin_install_reviews_id_seq'::regclass);


--
-- Name: plugin_youtubearr_channels id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_youtubearr_channels ALTER COLUMN id SET DEFAULT nextval('public.plugin_youtubearr_channels_id_seq'::regclass);


--
-- Name: post_process_logs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.post_process_logs ALTER COLUMN id SET DEFAULT nextval('public.post_process_logs_id_seq'::regclass);


--
-- Name: post_processes id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.post_processes ALTER COLUMN id SET DEFAULT nextval('public.post_processes_id_seq'::regclass);


--
-- Name: processables id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.processables ALTER COLUMN id SET DEFAULT nextval('public.processables_id_seq'::regclass);


--
-- Name: provider_migration_plan_rows id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_migration_plan_rows ALTER COLUMN id SET DEFAULT nextval('public.provider_migration_plan_rows_id_seq'::regclass);


--
-- Name: push_device_tokens id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.push_device_tokens ALTER COLUMN id SET DEFAULT nextval('public.push_device_tokens_id_seq'::regclass);


--
-- Name: queue_monitor id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.queue_monitor ALTER COLUMN id SET DEFAULT nextval('public.queue_monitor_id_seq'::regclass);


--
-- Name: rust_failed_jobs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.rust_failed_jobs ALTER COLUMN id SET DEFAULT nextval('public.rust_failed_jobs_id_seq'::regclass);


--
-- Name: seasons id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.seasons ALTER COLUMN id SET DEFAULT nextval('public.seasons_id_seq'::regclass);


--
-- Name: series id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series ALTER COLUMN id SET DEFAULT nextval('public.series_id_seq'::regclass);


--
-- Name: series_failovers id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_failovers ALTER COLUMN id SET DEFAULT nextval('public.series_failovers_id_seq'::regclass);


--
-- Name: settings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.settings ALTER COLUMN id SET DEFAULT nextval('public.settings_id_seq'::regclass);


--
-- Name: shared_stream_clients id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_clients ALTER COLUMN id SET DEFAULT nextval('public.shared_stream_clients_id_seq'::regclass);


--
-- Name: shared_stream_stats id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_stats ALTER COLUMN id SET DEFAULT nextval('public.shared_stream_stats_id_seq'::regclass);


--
-- Name: shared_streams id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_streams ALTER COLUMN id SET DEFAULT nextval('public.shared_streams_id_seq'::regclass);


--
-- Name: short_url_visits id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.short_url_visits ALTER COLUMN id SET DEFAULT nextval('public.short_url_visits_id_seq'::regclass);


--
-- Name: short_urls id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.short_urls ALTER COLUMN id SET DEFAULT nextval('public.short_urls_id_seq'::regclass);


--
-- Name: source_categories id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_categories ALTER COLUMN id SET DEFAULT nextval('public.source_categories_id_seq'::regclass);


--
-- Name: source_groups id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_groups ALTER COLUMN id SET DEFAULT nextval('public.source_groups_id_seq'::regclass);


--
-- Name: stream_file_settings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_file_settings ALTER COLUMN id SET DEFAULT nextval('public.stream_file_settings_id_seq'::regclass);


--
-- Name: stream_profiles id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_profiles ALTER COLUMN id SET DEFAULT nextval('public.stream_profiles_id_seq'::regclass);


--
-- Name: stream_watch_sessions id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_watch_sessions ALTER COLUMN id SET DEFAULT nextval('public.stream_watch_sessions_id_seq'::regclass);


--
-- Name: strm_file_mappings id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.strm_file_mappings ALTER COLUMN id SET DEFAULT nextval('public.strm_file_mappings_id_seq'::regclass);


--
-- Name: sync_runs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sync_runs ALTER COLUMN id SET DEFAULT nextval('public.sync_runs_id_seq'::regclass);


--
-- Name: table_column_preferences id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.table_column_preferences ALTER COLUMN id SET DEFAULT nextval('public.table_column_preferences_id_seq'::regclass);


--
-- Name: tags id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tags ALTER COLUMN id SET DEFAULT nextval('public.tags_id_seq'::regclass);


--
-- Name: tv_client_profiles id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_client_profiles ALTER COLUMN id SET DEFAULT nextval('public.tv_client_profiles_id_seq'::regclass);


--
-- Name: tv_device_logs id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_device_logs ALTER COLUMN id SET DEFAULT nextval('public.tv_device_logs_id_seq'::regclass);


--
-- Name: tv_devices id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_devices ALTER COLUMN id SET DEFAULT nextval('public.tv_devices_id_seq'::regclass);


--
-- Name: tv_home_screens id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens ALTER COLUMN id SET DEFAULT nextval('public.tv_home_screens_id_seq'::regclass);


--
-- Name: tv_notification_reads id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notification_reads ALTER COLUMN id SET DEFAULT nextval('public.tv_notification_reads_id_seq'::regclass);


--
-- Name: users id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.users ALTER COLUMN id SET DEFAULT nextval('public.users_id_seq'::regclass);


--
-- Name: viewer_favorites id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_favorites ALTER COLUMN id SET DEFAULT nextval('public.viewer_favorites_id_seq'::regclass);


--
-- Name: viewer_sports_follows id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_sports_follows ALTER COLUMN id SET DEFAULT nextval('public.viewer_sports_follows_id_seq'::regclass);


--
-- Name: viewer_watch_progress id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_watch_progress ALTER COLUMN id SET DEFAULT nextval('public.viewer_watch_progress_id_seq'::regclass);


--
-- Name: watch_history_integrations id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_integrations ALTER COLUMN id SET DEFAULT nextval('public.watch_history_integrations_id_seq'::regclass);


--
-- Name: watch_history_sync_states id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_sync_states ALTER COLUMN id SET DEFAULT nextval('public.watch_history_sync_states_id_seq'::regclass);


--
-- Name: aed_profiles aed_profiles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.aed_profiles
    ADD CONSTRAINT aed_profiles_pkey PRIMARY KEY (id);


--
-- Name: agent_conversation_messages agent_conversation_messages_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversation_messages
    ADD CONSTRAINT agent_conversation_messages_pkey PRIMARY KEY (id);


--
-- Name: agent_conversations agent_conversations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_pkey PRIMARY KEY (id);


--
-- Name: aio_streams_match_profiles aio_streams_match_profiles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.aio_streams_match_profiles
    ADD CONSTRAINT aio_streams_match_profiles_pkey PRIMARY KEY (id);


--
-- Name: arr_cache_movies arr_cache_movies_arr_integration_id_tmdb_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_cache_movies
    ADD CONSTRAINT arr_cache_movies_arr_integration_id_tmdb_id_unique UNIQUE (arr_integration_id, tmdb_id);


--
-- Name: arr_cache_movies arr_cache_movies_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_cache_movies
    ADD CONSTRAINT arr_cache_movies_pkey PRIMARY KEY (id);


--
-- Name: arr_integrations arr_integrations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_integrations
    ADD CONSTRAINT arr_integrations_pkey PRIMARY KEY (id);


--
-- Name: arr_integrations arr_integrations_webhook_secret_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_integrations
    ADD CONSTRAINT arr_integrations_webhook_secret_unique UNIQUE (webhook_secret);


--
-- Name: arr_queue_events arr_queue_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_queue_events
    ADD CONSTRAINT arr_queue_events_pkey PRIMARY KEY (id);


--
-- Name: assets assets_disk_path_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.assets
    ADD CONSTRAINT assets_disk_path_unique UNIQUE (disk, path);


--
-- Name: assets assets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.assets
    ADD CONSTRAINT assets_pkey PRIMARY KEY (id);


--
-- Name: authenticatables authenticatables_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authenticatables
    ADD CONSTRAINT authenticatables_pkey PRIMARY KEY (id);


--
-- Name: bouquet_playlist_alias bouquet_playlist_alias_bouquet_id_playlist_alias_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquet_playlist_alias
    ADD CONSTRAINT bouquet_playlist_alias_bouquet_id_playlist_alias_id_unique UNIQUE (bouquet_id, playlist_alias_id);


--
-- Name: bouquet_playlist_alias bouquet_playlist_alias_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquet_playlist_alias
    ADD CONSTRAINT bouquet_playlist_alias_pkey PRIMARY KEY (id);


--
-- Name: bouquets bouquets_custom_playlist_id_name_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_custom_playlist_id_name_unique UNIQUE (custom_playlist_id, name);


--
-- Name: bouquets bouquets_merged_playlist_id_name_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_merged_playlist_id_name_unique UNIQUE (merged_playlist_id, name);


--
-- Name: bouquets bouquets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_pkey PRIMARY KEY (id);


--
-- Name: bouquets bouquets_playlist_id_name_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_playlist_id_name_unique UNIQUE (playlist_id, name);


--
-- Name: breezy_sessions breezy_sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.breezy_sessions
    ADD CONSTRAINT breezy_sessions_pkey PRIMARY KEY (id);


--
-- Name: cache_locks cache_locks_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cache_locks
    ADD CONSTRAINT cache_locks_pkey PRIMARY KEY (key);


--
-- Name: cache cache_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cache
    ADD CONSTRAINT cache_pkey PRIMARY KEY (key);


--
-- Name: cached_content_file_dynamic_groups cached_content_file_dynamic_groups_cached_content_file_id_dynam; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_file_dynamic_groups
    ADD CONSTRAINT cached_content_file_dynamic_groups_cached_content_file_id_dynam UNIQUE (cached_content_file_id, dynamic_group_id);


--
-- Name: cached_content_file_dynamic_groups cached_content_file_dynamic_groups_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_file_dynamic_groups
    ADD CONSTRAINT cached_content_file_dynamic_groups_pkey PRIMARY KEY (id);


--
-- Name: cached_content_files cached_content_files_cacheable_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files
    ADD CONSTRAINT cached_content_files_cacheable_unique UNIQUE (cacheable_type, cacheable_id);


--
-- Name: cached_content_files cached_content_files_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files
    ADD CONSTRAINT cached_content_files_pkey PRIMARY KEY (id);


--
-- Name: cached_content_files cached_content_files_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files
    ADD CONSTRAINT cached_content_files_uuid_unique UNIQUE (uuid);


--
-- Name: categories categories_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_pkey PRIMARY KEY (id);


--
-- Name: channel_custom_playlist channel_custom_playlist_channel_id_custom_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_custom_playlist
    ADD CONSTRAINT channel_custom_playlist_channel_id_custom_playlist_id_unique UNIQUE (channel_id, custom_playlist_id);


--
-- Name: channel_failovers channel_failovers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_failovers
    ADD CONSTRAINT channel_failovers_pkey PRIMARY KEY (id);


--
-- Name: channel_scrubber_log_channels channel_scrubber_log_channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_log_channels
    ADD CONSTRAINT channel_scrubber_log_channels_pkey PRIMARY KEY (id);


--
-- Name: channel_scrubber_logs channel_scrubber_logs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_logs
    ADD CONSTRAINT channel_scrubber_logs_pkey PRIMARY KEY (id);


--
-- Name: channel_scrubbers channel_scrubbers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubbers
    ADD CONSTRAINT channel_scrubbers_pkey PRIMARY KEY (id);


--
-- Name: channels channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_pkey PRIMARY KEY (id);


--
-- Name: channels channels_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_uuid_unique UNIQUE (uuid);


--
-- Name: copilot_agent_memories copilot_agent_memories_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_agent_memories
    ADD CONSTRAINT copilot_agent_memories_pkey PRIMARY KEY (id);


--
-- Name: copilot_audit_logs copilot_audit_logs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_audit_logs
    ADD CONSTRAINT copilot_audit_logs_pkey PRIMARY KEY (id);


--
-- Name: copilot_conversations copilot_conversations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_conversations
    ADD CONSTRAINT copilot_conversations_pkey PRIMARY KEY (id);


--
-- Name: copilot_agent_memories copilot_memory_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_agent_memories
    ADD CONSTRAINT copilot_memory_unique UNIQUE (participant_type, participant_id, panel_id, tenant_type, tenant_id, key);


--
-- Name: copilot_messages copilot_messages_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_messages
    ADD CONSTRAINT copilot_messages_pkey PRIMARY KEY (id);


--
-- Name: copilot_rate_limits copilot_rate_limits_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_rate_limits
    ADD CONSTRAINT copilot_rate_limits_pkey PRIMARY KEY (id);


--
-- Name: copilot_rate_limits copilot_rate_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_rate_limits
    ADD CONSTRAINT copilot_rate_unique UNIQUE (panel_id, tenant_type, tenant_id, participant_type, participant_id);


--
-- Name: copilot_token_usages copilot_token_usages_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_token_usages
    ADD CONSTRAINT copilot_token_usages_pkey PRIMARY KEY (id);


--
-- Name: copilot_tool_calls copilot_tool_calls_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_tool_calls
    ADD CONSTRAINT copilot_tool_calls_pkey PRIMARY KEY (id);


--
-- Name: custom_playlists custom_playlists_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists
    ADD CONSTRAINT custom_playlists_pkey PRIMARY KEY (id);


--
-- Name: custom_playlists custom_playlists_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists
    ADD CONSTRAINT custom_playlists_uuid_unique UNIQUE (uuid);


--
-- Name: device_authorizations device_authorizations_device_code_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.device_authorizations
    ADD CONSTRAINT device_authorizations_device_code_unique UNIQUE (device_code);


--
-- Name: device_authorizations device_authorizations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.device_authorizations
    ADD CONSTRAINT device_authorizations_pkey PRIMARY KEY (id);


--
-- Name: device_authorizations device_authorizations_user_code_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.device_authorizations
    ADD CONSTRAINT device_authorizations_user_code_unique UNIQUE (user_code);


--
-- Name: dvr_recording_rules dvr_recording_rules_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_pkey PRIMARY KEY (id);


--
-- Name: dvr_recordings dvr_recordings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_pkey PRIMARY KEY (id);


--
-- Name: dvr_recordings dvr_recordings_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_uuid_unique UNIQUE (uuid);


--
-- Name: dvr_settings dvr_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_settings
    ADD CONSTRAINT dvr_settings_pkey PRIMARY KEY (id);


--
-- Name: dynamic_group_item_snapshots dynamic_group_item_snapshots_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_item_snapshots
    ADD CONSTRAINT dynamic_group_item_snapshots_pkey PRIMARY KEY (id);


--
-- Name: dynamic_group_items dynamic_group_items_dynamic_group_id_item_type_item_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_items
    ADD CONSTRAINT dynamic_group_items_dynamic_group_id_item_type_item_id_unique UNIQUE (dynamic_group_id, item_type, item_id);


--
-- Name: dynamic_group_items dynamic_group_items_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_items
    ADD CONSTRAINT dynamic_group_items_pkey PRIMARY KEY (id);


--
-- Name: dynamic_groups dynamic_groups_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_groups
    ADD CONSTRAINT dynamic_groups_pkey PRIMARY KEY (id);


--
-- Name: dynamic_groups dynamic_groups_playlist_id_type_source_name_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_groups
    ADD CONSTRAINT dynamic_groups_playlist_id_type_source_name_unique UNIQUE (playlist_id, type, source, name);


--
-- Name: emby_library_mappings emby_library_mapping_source_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.emby_library_mappings
    ADD CONSTRAINT emby_library_mapping_source_unique UNIQUE (media_server_integration_id, source_kind, source_identifier, source_label, collection_type);


--
-- Name: emby_library_mappings emby_library_mappings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.emby_library_mappings
    ADD CONSTRAINT emby_library_mappings_pkey PRIMARY KEY (id);


--
-- Name: emby_library_mappings emby_library_mappings_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.emby_library_mappings
    ADD CONSTRAINT emby_library_mappings_uuid_unique UNIQUE (uuid);


--
-- Name: epg_channels epg_channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_channels
    ADD CONSTRAINT epg_channels_pkey PRIMARY KEY (id);


--
-- Name: epg_channels epg_channels_source_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_channels
    ADD CONSTRAINT epg_channels_source_id_unique UNIQUE (source_id);


--
-- Name: epg_map_candidates epg_map_candidates_epg_map_id_channel_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_map_candidates
    ADD CONSTRAINT epg_map_candidates_epg_map_id_channel_id_unique UNIQUE (epg_map_id, channel_id);


--
-- Name: epg_map_candidates epg_map_candidates_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_map_candidates
    ADD CONSTRAINT epg_map_candidates_pkey PRIMARY KEY (id);


--
-- Name: epg_maps epg_maps_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_maps
    ADD CONSTRAINT epg_maps_pkey PRIMARY KEY (id);


--
-- Name: epg_programmes epg_programmes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_programmes
    ADD CONSTRAINT epg_programmes_pkey PRIMARY KEY (id);


--
-- Name: epgs epgs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epgs
    ADD CONSTRAINT epgs_pkey PRIMARY KEY (id);


--
-- Name: epgs epgs_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epgs
    ADD CONSTRAINT epgs_uuid_unique UNIQUE (uuid);


--
-- Name: episode_failovers episode_failovers_episode_id_episode_failover_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episode_failovers
    ADD CONSTRAINT episode_failovers_episode_id_episode_failover_id_unique UNIQUE (episode_id, episode_failover_id);


--
-- Name: episode_failovers episode_failovers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episode_failovers
    ADD CONSTRAINT episode_failovers_pkey PRIMARY KEY (id);


--
-- Name: episodes episodes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_pkey PRIMARY KEY (id);


--
-- Name: episodes episodes_source_episode_id_playlist_id_series_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_source_episode_id_playlist_id_series_id_unique UNIQUE (source_episode_id, playlist_id, series_id);


--
-- Name: exports exports_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.exports
    ADD CONSTRAINT exports_pkey PRIMARY KEY (id);


--
-- Name: extension_plugin_run_logs extension_plugin_run_logs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_run_logs
    ADD CONSTRAINT extension_plugin_run_logs_pkey PRIMARY KEY (id);


--
-- Name: extension_plugin_runs extension_plugin_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_runs
    ADD CONSTRAINT extension_plugin_runs_pkey PRIMARY KEY (id);


--
-- Name: extension_plugins extension_plugins_path_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugins
    ADD CONSTRAINT extension_plugins_path_unique UNIQUE (path);


--
-- Name: extension_plugins extension_plugins_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugins
    ADD CONSTRAINT extension_plugins_pkey PRIMARY KEY (id);


--
-- Name: extension_plugins extension_plugins_plugin_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugins
    ADD CONSTRAINT extension_plugins_plugin_id_unique UNIQUE (plugin_id);


--
-- Name: failed_import_rows failed_import_rows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.failed_import_rows
    ADD CONSTRAINT failed_import_rows_pkey PRIMARY KEY (id);


--
-- Name: failed_jobs failed_jobs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.failed_jobs
    ADD CONSTRAINT failed_jobs_pkey PRIMARY KEY (id);


--
-- Name: failed_jobs failed_jobs_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.failed_jobs
    ADD CONSTRAINT failed_jobs_uuid_unique UNIQUE (uuid);


--
-- Name: groups groups_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_pkey PRIMARY KEY (id);


--
-- Name: imports imports_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.imports
    ADD CONSTRAINT imports_pkey PRIMARY KEY (id);


--
-- Name: job_batches job_batches_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.job_batches
    ADD CONSTRAINT job_batches_pkey PRIMARY KEY (id);


--
-- Name: jobs jobs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.jobs
    ADD CONSTRAINT jobs_pkey PRIMARY KEY (id);


--
-- Name: media_requests media_requests_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_requests
    ADD CONSTRAINT media_requests_pkey PRIMARY KEY (id);


--
-- Name: media_server_integrations media_server_integrations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_server_integrations
    ADD CONSTRAINT media_server_integrations_pkey PRIMARY KEY (id);


--
-- Name: media_source_matches media_source_matches_channel_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_channel_id_unique UNIQUE (channel_id);


--
-- Name: media_source_matches media_source_matches_episode_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_episode_id_unique UNIQUE (episode_id);


--
-- Name: media_source_matches media_source_matches_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_pkey PRIMARY KEY (id);


--
-- Name: merged_epg_epg merged_epg_epg_merged_epg_id_epg_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_epg_epg
    ADD CONSTRAINT merged_epg_epg_merged_epg_id_epg_id_unique UNIQUE (merged_epg_id, epg_id);


--
-- Name: merged_playlists merged_playlists_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists
    ADD CONSTRAINT merged_playlists_pkey PRIMARY KEY (id);


--
-- Name: merged_playlists merged_playlists_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists
    ADD CONSTRAINT merged_playlists_uuid_unique UNIQUE (uuid);


--
-- Name: migrations migrations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.migrations
    ADD CONSTRAINT migrations_pkey PRIMARY KEY (id);


--
-- Name: network_content network_content_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_content
    ADD CONSTRAINT network_content_pkey PRIMARY KEY (id);


--
-- Name: network_content network_content_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_content
    ADD CONSTRAINT network_content_unique UNIQUE (network_id, contentable_type, contentable_id);


--
-- Name: network_programmes network_programmes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_programmes
    ADD CONSTRAINT network_programmes_pkey PRIMARY KEY (id);


--
-- Name: networks networks_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.networks
    ADD CONSTRAINT networks_pkey PRIMARY KEY (id);


--
-- Name: networks networks_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.networks
    ADD CONSTRAINT networks_uuid_unique UNIQUE (uuid);


--
-- Name: notifications notifications_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notifications
    ADD CONSTRAINT notifications_pkey PRIMARY KEY (id);


--
-- Name: playlist_auth_watch_history_integration pa_whi_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auth_watch_history_integration
    ADD CONSTRAINT pa_whi_unique UNIQUE (playlist_auth_id, watch_history_integration_id);


--
-- Name: password_reset_tokens password_reset_tokens_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.password_reset_tokens
    ADD CONSTRAINT password_reset_tokens_pkey PRIMARY KEY (email);


--
-- Name: personal_access_tokens personal_access_tokens_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.personal_access_tokens
    ADD CONSTRAINT personal_access_tokens_pkey PRIMARY KEY (id);


--
-- Name: personal_access_tokens personal_access_tokens_token_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.personal_access_tokens
    ADD CONSTRAINT personal_access_tokens_token_unique UNIQUE (token);


--
-- Name: playlist_aliases playlist_aliases_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_pkey PRIMARY KEY (id);


--
-- Name: playlist_aliases playlist_aliases_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_uuid_unique UNIQUE (uuid);


--
-- Name: playlist_auth_watch_history_integration playlist_auth_watch_history_integration_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auth_watch_history_integration
    ADD CONSTRAINT playlist_auth_watch_history_integration_pkey PRIMARY KEY (id);


--
-- Name: playlist_auths playlist_auths_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auths
    ADD CONSTRAINT playlist_auths_pkey PRIMARY KEY (id);


--
-- Name: playlist_profiles playlist_profiles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_profiles
    ADD CONSTRAINT playlist_profiles_pkey PRIMARY KEY (id);


--
-- Name: playlist_request_settings playlist_request_settings_custom_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_custom_playlist_id_unique UNIQUE (custom_playlist_id);


--
-- Name: playlist_request_settings playlist_request_settings_merged_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_merged_playlist_id_unique UNIQUE (merged_playlist_id);


--
-- Name: playlist_request_settings playlist_request_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_pkey PRIMARY KEY (id);


--
-- Name: playlist_request_settings playlist_request_settings_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_playlist_id_unique UNIQUE (playlist_id);


--
-- Name: playlist_sync_status_logs playlist_sync_status_logs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_status_logs
    ADD CONSTRAINT playlist_sync_status_logs_pkey PRIMARY KEY (id);


--
-- Name: playlist_sync_statuses playlist_sync_statuses_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_statuses
    ADD CONSTRAINT playlist_sync_statuses_pkey PRIMARY KEY (id);


--
-- Name: playlist_viewers playlist_viewers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_viewers
    ADD CONSTRAINT playlist_viewers_pkey PRIMARY KEY (id);


--
-- Name: playlist_viewers playlist_viewers_ulid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_viewers
    ADD CONSTRAINT playlist_viewers_ulid_unique UNIQUE (ulid);


--
-- Name: playlists playlists_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists
    ADD CONSTRAINT playlists_pkey PRIMARY KEY (id);


--
-- Name: playlists playlists_uuid_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists
    ADD CONSTRAINT playlists_uuid_unique UNIQUE (uuid);


--
-- Name: plugin_install_reviews plugin_install_reviews_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_install_reviews
    ADD CONSTRAINT plugin_install_reviews_pkey PRIMARY KEY (id);


--
-- Name: plugin_youtubearr_channels plugin_youtubearr_channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_youtubearr_channels
    ADD CONSTRAINT plugin_youtubearr_channels_pkey PRIMARY KEY (id);


--
-- Name: post_process_logs post_process_logs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.post_process_logs
    ADD CONSTRAINT post_process_logs_pkey PRIMARY KEY (id);


--
-- Name: post_processes post_processes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.post_processes
    ADD CONSTRAINT post_processes_pkey PRIMARY KEY (id);


--
-- Name: processables processables_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.processables
    ADD CONSTRAINT processables_pkey PRIMARY KEY (id);


--
-- Name: provider_migration_plan_rows provider_migration_plan_rows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_migration_plan_rows
    ADD CONSTRAINT provider_migration_plan_rows_pkey PRIMARY KEY (id);


--
-- Name: push_device_tokens push_device_tokens_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.push_device_tokens
    ADD CONSTRAINT push_device_tokens_pkey PRIMARY KEY (id);


--
-- Name: push_device_tokens push_device_tokens_token_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.push_device_tokens
    ADD CONSTRAINT push_device_tokens_token_unique UNIQUE (token);


--
-- Name: queue_monitor queue_monitor_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.queue_monitor
    ADD CONSTRAINT queue_monitor_pkey PRIMARY KEY (id);


--
-- Name: rust_failed_jobs rust_failed_jobs_job_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.rust_failed_jobs
    ADD CONSTRAINT rust_failed_jobs_job_id_unique UNIQUE (job_id);


--
-- Name: rust_failed_jobs rust_failed_jobs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.rust_failed_jobs
    ADD CONSTRAINT rust_failed_jobs_pkey PRIMARY KEY (id);


--
-- Name: seasons seasons_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.seasons
    ADD CONSTRAINT seasons_pkey PRIMARY KEY (id);


--
-- Name: series_custom_playlist series_custom_playlist_series_id_custom_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_custom_playlist
    ADD CONSTRAINT series_custom_playlist_series_id_custom_playlist_id_unique UNIQUE (series_id, custom_playlist_id);


--
-- Name: series_failovers series_failovers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_failovers
    ADD CONSTRAINT series_failovers_pkey PRIMARY KEY (id);


--
-- Name: series_failovers series_failovers_series_id_series_failover_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_failovers
    ADD CONSTRAINT series_failovers_series_id_series_failover_id_unique UNIQUE (series_id, series_failover_id);


--
-- Name: series series_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_pkey PRIMARY KEY (id);


--
-- Name: series series_playlist_source_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_playlist_source_unique UNIQUE (playlist_id, source_series_id);


--
-- Name: sessions sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sessions
    ADD CONSTRAINT sessions_pkey PRIMARY KEY (id);


--
-- Name: settings settings_group_name_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.settings
    ADD CONSTRAINT settings_group_name_unique UNIQUE ("group", name);


--
-- Name: settings settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.settings
    ADD CONSTRAINT settings_pkey PRIMARY KEY (id);


--
-- Name: shared_stream_clients shared_stream_clients_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_clients
    ADD CONSTRAINT shared_stream_clients_pkey PRIMARY KEY (id);


--
-- Name: shared_stream_clients shared_stream_clients_stream_id_client_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_clients
    ADD CONSTRAINT shared_stream_clients_stream_id_client_id_unique UNIQUE (stream_id, client_id);


--
-- Name: shared_stream_stats shared_stream_stats_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_stats
    ADD CONSTRAINT shared_stream_stats_pkey PRIMARY KEY (id);


--
-- Name: shared_streams shared_streams_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_streams
    ADD CONSTRAINT shared_streams_pkey PRIMARY KEY (id);


--
-- Name: shared_streams shared_streams_stream_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_streams
    ADD CONSTRAINT shared_streams_stream_id_unique UNIQUE (stream_id);


--
-- Name: short_url_visits short_url_visits_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.short_url_visits
    ADD CONSTRAINT short_url_visits_pkey PRIMARY KEY (id);


--
-- Name: short_urls short_urls_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.short_urls
    ADD CONSTRAINT short_urls_pkey PRIMARY KEY (id);


--
-- Name: short_urls short_urls_url_key_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.short_urls
    ADD CONSTRAINT short_urls_url_key_unique UNIQUE (url_key);


--
-- Name: source_categories source_categories_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_categories
    ADD CONSTRAINT source_categories_pkey PRIMARY KEY (id);


--
-- Name: source_categories source_categories_source_category_id_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_categories
    ADD CONSTRAINT source_categories_source_category_id_playlist_id_unique UNIQUE (source_category_id, playlist_id);


--
-- Name: source_groups source_groups_name_playlist_id_type_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_groups
    ADD CONSTRAINT source_groups_name_playlist_id_type_unique UNIQUE (name, playlist_id, type);


--
-- Name: source_groups source_groups_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_groups
    ADD CONSTRAINT source_groups_pkey PRIMARY KEY (id);


--
-- Name: stream_file_settings stream_file_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_file_settings
    ADD CONSTRAINT stream_file_settings_pkey PRIMARY KEY (id);


--
-- Name: stream_profiles stream_profiles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_profiles
    ADD CONSTRAINT stream_profiles_pkey PRIMARY KEY (id);


--
-- Name: stream_watch_sessions stream_watch_sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_watch_sessions
    ADD CONSTRAINT stream_watch_sessions_pkey PRIMARY KEY (id);


--
-- Name: strm_file_mappings strm_file_mappings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.strm_file_mappings
    ADD CONSTRAINT strm_file_mappings_pkey PRIMARY KEY (id);


--
-- Name: sync_runs sync_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sync_runs
    ADD CONSTRAINT sync_runs_pkey PRIMARY KEY (id);


--
-- Name: table_column_preferences table_column_preferences_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.table_column_preferences
    ADD CONSTRAINT table_column_preferences_pkey PRIMARY KEY (id);


--
-- Name: table_column_preferences table_column_preferences_user_id_table_key_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.table_column_preferences
    ADD CONSTRAINT table_column_preferences_user_id_table_key_unique UNIQUE (user_id, table_key);


--
-- Name: taggables taggables_tag_id_taggable_id_taggable_type_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.taggables
    ADD CONSTRAINT taggables_tag_id_taggable_id_taggable_type_unique UNIQUE (tag_id, taggable_id, taggable_type);


--
-- Name: tags tags_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tags
    ADD CONSTRAINT tags_pkey PRIMARY KEY (id);


--
-- Name: tv_client_profiles tv_client_profiles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_client_profiles
    ADD CONSTRAINT tv_client_profiles_pkey PRIMARY KEY (id);


--
-- Name: tv_device_logs tv_device_logs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_device_logs
    ADD CONSTRAINT tv_device_logs_pkey PRIMARY KEY (id);


--
-- Name: tv_devices tv_devices_device_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_devices
    ADD CONSTRAINT tv_devices_device_id_unique UNIQUE (device_id);


--
-- Name: tv_devices tv_devices_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_devices
    ADD CONSTRAINT tv_devices_pkey PRIMARY KEY (id);


--
-- Name: tv_home_screens tv_home_screens_custom_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_custom_playlist_id_unique UNIQUE (custom_playlist_id);


--
-- Name: tv_home_screens tv_home_screens_merged_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_merged_playlist_id_unique UNIQUE (merged_playlist_id);


--
-- Name: tv_home_screens tv_home_screens_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_pkey PRIMARY KEY (id);


--
-- Name: tv_home_screens tv_home_screens_playlist_alias_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_playlist_alias_id_unique UNIQUE (playlist_alias_id);


--
-- Name: tv_home_screens tv_home_screens_playlist_id_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_playlist_id_unique UNIQUE (playlist_id);


--
-- Name: tv_notification_reads tv_notification_reads_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notification_reads
    ADD CONSTRAINT tv_notification_reads_pkey PRIMARY KEY (id);


--
-- Name: tv_notification_reads tv_notification_reads_tv_notification_id_playlist_auth_id_uniqu; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notification_reads
    ADD CONSTRAINT tv_notification_reads_tv_notification_id_playlist_auth_id_uniqu UNIQUE (tv_notification_id, playlist_auth_id);


--
-- Name: tv_notifications tv_notifications_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notifications
    ADD CONSTRAINT tv_notifications_pkey PRIMARY KEY (id);


--
-- Name: authenticatables unique_playlist_auth_id; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authenticatables
    ADD CONSTRAINT unique_playlist_auth_id UNIQUE (playlist_auth_id);


--
-- Name: users users_email_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_email_unique UNIQUE (email);


--
-- Name: users users_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_pkey PRIMARY KEY (id);


--
-- Name: viewer_favorites viewer_favorites_aio_item_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_favorites
    ADD CONSTRAINT viewer_favorites_aio_item_unique UNIQUE (playlist_viewer_id, aio_item_id);


--
-- Name: viewer_favorites viewer_favorites_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_favorites
    ADD CONSTRAINT viewer_favorites_pkey PRIMARY KEY (id);


--
-- Name: viewer_favorites viewer_favorites_stream_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_favorites
    ADD CONSTRAINT viewer_favorites_stream_unique UNIQUE (playlist_viewer_id, content_type, stream_id);


--
-- Name: viewer_sports_follows viewer_sports_follows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_sports_follows
    ADD CONSTRAINT viewer_sports_follows_pkey PRIMARY KEY (id);


--
-- Name: viewer_sports_follows viewer_sports_follows_playlist_viewer_id_team_key_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_sports_follows
    ADD CONSTRAINT viewer_sports_follows_playlist_viewer_id_team_key_unique UNIQUE (playlist_viewer_id, team_key);


--
-- Name: viewer_watch_progress viewer_watch_progress_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_watch_progress
    ADD CONSTRAINT viewer_watch_progress_pkey PRIMARY KEY (id);


--
-- Name: viewer_watch_progress viewer_watch_progress_playlist_viewer_id_content_type_stream_id; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_watch_progress
    ADD CONSTRAINT viewer_watch_progress_playlist_viewer_id_content_type_stream_id UNIQUE (playlist_viewer_id, content_type, stream_id);


--
-- Name: viewer_watch_progress vwp_viewer_aio_item_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_watch_progress
    ADD CONSTRAINT vwp_viewer_aio_item_unique UNIQUE (playlist_viewer_id, aio_item_id);


--
-- Name: watch_history_integrations watch_history_integrations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_integrations
    ADD CONSTRAINT watch_history_integrations_pkey PRIMARY KEY (id);


--
-- Name: watch_history_sync_states watch_history_sync_states_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_sync_states
    ADD CONSTRAINT watch_history_sync_states_pkey PRIMARY KEY (id);


--
-- Name: watch_history_sync_states whss_integration_progress_unique; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_sync_states
    ADD CONSTRAINT whss_integration_progress_unique UNIQUE (watch_history_integration_id, viewer_watch_progress_id);


--
-- Name: agent_conversation_messages_conversation_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX agent_conversation_messages_conversation_id_index ON public.agent_conversation_messages USING btree (conversation_id);


--
-- Name: arr_integrations_user_id_enabled_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX arr_integrations_user_id_enabled_index ON public.arr_integrations USING btree (user_id, enabled);


--
-- Name: arr_queue_events_arr_integration_id_download_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX arr_queue_events_arr_integration_id_download_id_index ON public.arr_queue_events USING btree (arr_integration_id, download_id);


--
-- Name: arr_queue_events_arr_integration_id_external_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX arr_queue_events_arr_integration_id_external_id_index ON public.arr_queue_events USING btree (arr_integration_id, external_id);


--
-- Name: arr_queue_events_user_id_last_event_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX arr_queue_events_user_id_last_event_at_index ON public.arr_queue_events USING btree (user_id, last_event_at);


--
-- Name: assets_source_is_image_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX assets_source_is_image_index ON public.assets USING btree (source, is_image);


--
-- Name: authenticatables_authenticatable_type_authenticatable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX authenticatables_authenticatable_type_authenticatable_id_index ON public.authenticatables USING btree (authenticatable_type, authenticatable_id);


--
-- Name: bouquet_playlist_alias_playlist_alias_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX bouquet_playlist_alias_playlist_alias_id_index ON public.bouquet_playlist_alias USING btree (playlist_alias_id);


--
-- Name: bouquets_user_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX bouquets_user_id_index ON public.bouquets USING btree (user_id);


--
-- Name: breezy_sessions_authenticatable_type_authenticatable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX breezy_sessions_authenticatable_type_authenticatable_id_index ON public.breezy_sessions USING btree (authenticatable_type, authenticatable_id);


--
-- Name: cached_content_file_dynamic_groups_dynamic_group_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX cached_content_file_dynamic_groups_dynamic_group_id_index ON public.cached_content_file_dynamic_groups USING btree (dynamic_group_id);


--
-- Name: cached_content_files_cacheable_type_cacheable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX cached_content_files_cacheable_type_cacheable_id_index ON public.cached_content_files USING btree (cacheable_type, cacheable_id);


--
-- Name: cached_content_files_content_fingerprint_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX cached_content_files_content_fingerprint_status_index ON public.cached_content_files USING btree (content_fingerprint, status);


--
-- Name: cached_content_files_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX cached_content_files_status_index ON public.cached_content_files USING btree (status);


--
-- Name: channel_custom_playlist_channel_number_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_custom_playlist_channel_number_index ON public.channel_custom_playlist USING btree (channel_number);


--
-- Name: channel_custom_playlist_custom_playlist_id_channel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_custom_playlist_custom_playlist_id_channel_id_index ON public.channel_custom_playlist USING btree (custom_playlist_id, channel_id);


--
-- Name: channel_custom_playlist_sort_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_custom_playlist_sort_index ON public.channel_custom_playlist USING btree (sort);


--
-- Name: channel_failovers_channel_failover_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_failovers_channel_failover_id_index ON public.channel_failovers USING btree (channel_failover_id);


--
-- Name: channel_failovers_channel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_failovers_channel_id_index ON public.channel_failovers USING btree (channel_id);


--
-- Name: channel_scrubber_log_channels_channel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_scrubber_log_channels_channel_id_index ON public.channel_scrubber_log_channels USING btree (channel_id);


--
-- Name: channel_scrubber_log_channels_channel_scrubber_log_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channel_scrubber_log_channels_channel_scrubber_log_id_index ON public.channel_scrubber_log_channels USING btree (channel_scrubber_log_id);


--
-- Name: channels_aio_lookup_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_aio_lookup_index ON public.channels USING btree (aio_integration_id, aio_item_id, aio_type);


--
-- Name: channels_catchup_channel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_catchup_channel_id_index ON public.channels USING btree (catchup_channel_id);


--
-- Name: channels_network_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_network_id_index ON public.channels USING btree (network_id);


--
-- Name: channels_playlist_enabled_epg_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_playlist_enabled_epg_idx ON public.channels USING btree (playlist_id, enabled, epg_channel_id);


--
-- Name: channels_playlist_enabled_stream_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_playlist_enabled_stream_idx ON public.channels USING btree (playlist_id, enabled, stream_id);


--
-- Name: channels_playlist_tmdb_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_playlist_tmdb_idx ON public.channels USING btree (playlist_id, tmdb_id);


--
-- Name: channels_tvg_type_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX channels_tvg_type_index ON public.channels USING btree (tvg_type);


--
-- Name: conversation_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX conversation_index ON public.agent_conversation_messages USING btree (conversation_id, participant_type, participant_id, updated_at);


--
-- Name: copilot_agent_memories_key_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_agent_memories_key_index ON public.copilot_agent_memories USING btree (key);


--
-- Name: copilot_agent_memories_panel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_agent_memories_panel_id_index ON public.copilot_agent_memories USING btree (panel_id);


--
-- Name: copilot_agent_memories_participant_type_participant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_agent_memories_participant_type_participant_id_index ON public.copilot_agent_memories USING btree (participant_type, participant_id);


--
-- Name: copilot_agent_memories_tenant_type_tenant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_agent_memories_tenant_type_tenant_id_index ON public.copilot_agent_memories USING btree (tenant_type, tenant_id);


--
-- Name: copilot_audit_logs_panel_id_action_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_audit_logs_panel_id_action_index ON public.copilot_audit_logs USING btree (panel_id, action);


--
-- Name: copilot_audit_logs_panel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_audit_logs_panel_id_index ON public.copilot_audit_logs USING btree (panel_id);


--
-- Name: copilot_audit_logs_participant_type_participant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_audit_logs_participant_type_participant_id_index ON public.copilot_audit_logs USING btree (participant_type, participant_id);


--
-- Name: copilot_audit_logs_tenant_type_tenant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_audit_logs_tenant_type_tenant_id_index ON public.copilot_audit_logs USING btree (tenant_type, tenant_id);


--
-- Name: copilot_audit_participant_time; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_audit_participant_time ON public.copilot_audit_logs USING btree (participant_type, participant_id, created_at);


--
-- Name: copilot_conv_panel_participant; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_conv_panel_participant ON public.copilot_conversations USING btree (panel_id, participant_type, participant_id);


--
-- Name: copilot_conv_panel_tenant; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_conv_panel_tenant ON public.copilot_conversations USING btree (panel_id, tenant_type, tenant_id);


--
-- Name: copilot_conversations_panel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_conversations_panel_id_index ON public.copilot_conversations USING btree (panel_id);


--
-- Name: copilot_conversations_participant_type_participant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_conversations_participant_type_participant_id_index ON public.copilot_conversations USING btree (participant_type, participant_id);


--
-- Name: copilot_conversations_tenant_type_tenant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_conversations_tenant_type_tenant_id_index ON public.copilot_conversations USING btree (tenant_type, tenant_id);


--
-- Name: copilot_messages_conversation_id_created_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_messages_conversation_id_created_at_index ON public.copilot_messages USING btree (conversation_id, created_at);


--
-- Name: copilot_messages_conversation_id_rating_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_messages_conversation_id_rating_index ON public.copilot_messages USING btree (conversation_id, rating);


--
-- Name: copilot_rate_limits_panel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_rate_limits_panel_id_index ON public.copilot_rate_limits USING btree (panel_id);


--
-- Name: copilot_rate_limits_participant_type_participant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_rate_limits_participant_type_participant_id_index ON public.copilot_rate_limits USING btree (participant_type, participant_id);


--
-- Name: copilot_rate_limits_tenant_type_tenant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_rate_limits_tenant_type_tenant_id_index ON public.copilot_rate_limits USING btree (tenant_type, tenant_id);


--
-- Name: copilot_rate_panel_tenant; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_rate_panel_tenant ON public.copilot_rate_limits USING btree (panel_id, tenant_type, tenant_id);


--
-- Name: copilot_token_usages_panel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_token_usages_panel_id_index ON public.copilot_token_usages USING btree (panel_id);


--
-- Name: copilot_token_usages_participant_type_participant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_token_usages_participant_type_participant_id_index ON public.copilot_token_usages USING btree (participant_type, participant_id);


--
-- Name: copilot_token_usages_tenant_type_tenant_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_token_usages_tenant_type_tenant_id_index ON public.copilot_token_usages USING btree (tenant_type, tenant_id);


--
-- Name: copilot_token_usages_usage_date_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_token_usages_usage_date_index ON public.copilot_token_usages USING btree (usage_date);


--
-- Name: copilot_tool_calls_message_id_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_tool_calls_message_id_status_index ON public.copilot_tool_calls USING btree (message_id, status);


--
-- Name: copilot_tool_calls_provider_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_tool_calls_provider_id_index ON public.copilot_tool_calls USING btree (provider_id);


--
-- Name: copilot_usage_panel_tenant_date; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_usage_panel_tenant_date ON public.copilot_token_usages USING btree (panel_id, tenant_type, tenant_id, usage_date);


--
-- Name: copilot_usage_participant_date; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX copilot_usage_participant_date ON public.copilot_token_usages USING btree (participant_type, participant_id, usage_date);


--
-- Name: device_authorizations_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX device_authorizations_status_index ON public.device_authorizations USING btree (status);


--
-- Name: dgi_snap_group_run_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dgi_snap_group_run_idx ON public.dynamic_group_item_snapshots USING btree (dynamic_group_id, sync_run_id);


--
-- Name: dgi_snap_group_time_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dgi_snap_group_time_idx ON public.dynamic_group_item_snapshots USING btree (dynamic_group_id, captured_at);


--
-- Name: dgi_snap_run_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dgi_snap_run_idx ON public.dynamic_group_item_snapshots USING btree (sync_run_id);


--
-- Name: dvr_recording_rules_playlist_auth_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recording_rules_playlist_auth_id_index ON public.dvr_recording_rules USING btree (playlist_auth_id);


--
-- Name: dvr_recording_rules_programme_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recording_rules_programme_id_index ON public.dvr_recording_rules USING btree (programme_id);


--
-- Name: dvr_recording_rules_series_key_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recording_rules_series_key_idx ON public.dvr_recording_rules USING btree (series_key);


--
-- Name: dvr_recordings_dvr_setting_id_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_dvr_setting_id_status_index ON public.dvr_recordings USING btree (dvr_setting_id, status);


--
-- Name: dvr_recordings_playlist_auth_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_playlist_auth_id_index ON public.dvr_recordings USING btree (playlist_auth_id);


--
-- Name: dvr_recordings_scheduled_end_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_scheduled_end_index ON public.dvr_recordings USING btree (scheduled_end);


--
-- Name: dvr_recordings_scheduled_start_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_scheduled_start_index ON public.dvr_recordings USING btree (scheduled_start);


--
-- Name: dvr_recordings_series_key_programme_start_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_series_key_programme_start_idx ON public.dvr_recordings USING btree (series_key, programme_start);


--
-- Name: dvr_recordings_setting_file_path_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_setting_file_path_idx ON public.dvr_recordings USING btree (dvr_setting_id, file_path);


--
-- Name: dvr_recordings_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dvr_recordings_status_index ON public.dvr_recordings USING btree (status);


--
-- Name: dynamic_group_items_item_type_item_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX dynamic_group_items_item_type_item_id_index ON public.dynamic_group_items USING btree (item_type, item_id);


--
-- Name: emby_library_mappings_media_server_integration_id_enabled_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX emby_library_mappings_media_server_integration_id_enabled_index ON public.emby_library_mappings USING btree (media_server_integration_id, enabled);


--
-- Name: epg_map_candidates_epg_map_id_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epg_map_candidates_epg_map_id_status_index ON public.epg_map_candidates USING btree (epg_map_id, status);


--
-- Name: epg_map_candidates_epg_map_id_top_confidence_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epg_map_candidates_epg_map_id_top_confidence_index ON public.epg_map_candidates USING btree (epg_map_id, top_confidence);


--
-- Name: epg_programmes_epg_channel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epg_programmes_epg_channel_id_index ON public.epg_programmes USING btree (epg_channel_id);


--
-- Name: epg_programmes_epg_channel_id_start_time_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epg_programmes_epg_channel_id_start_time_index ON public.epg_programmes USING btree (epg_channel_id, start_time);


--
-- Name: epg_programmes_epg_id_start_time_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epg_programmes_epg_id_start_time_index ON public.epg_programmes USING btree (epg_id, start_time);


--
-- Name: epg_programmes_start_time_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epg_programmes_start_time_index ON public.epg_programmes USING btree (start_time);


--
-- Name: epgs_is_merged_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX epgs_is_merged_index ON public.epgs USING btree (is_merged);


--
-- Name: episodes_tmdb_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX episodes_tmdb_id_index ON public.episodes USING btree (tmdb_id);


--
-- Name: extension_plugin_runs_status_last_heartbeat_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX extension_plugin_runs_status_last_heartbeat_at_index ON public.extension_plugin_runs USING btree (status, last_heartbeat_at);


--
-- Name: extension_plugins_trust_integrity_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX extension_plugins_trust_integrity_idx ON public.extension_plugins USING btree (trust_state, integrity_status);


--
-- Name: groups_deleted_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX groups_deleted_at_index ON public.groups USING btree (deleted_at);


--
-- Name: groups_source_group_id_playlist_id_type_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX groups_source_group_id_playlist_id_type_index ON public.groups USING btree (source_group_id, playlist_id, type);


--
-- Name: idx_channels_custom_playlist_id; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_custom_playlist_id ON public.channels USING btree (custom_playlist_id);


--
-- Name: idx_channels_enabled; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_enabled ON public.channels USING btree (enabled);


--
-- Name: idx_channels_epg_channel; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_epg_channel ON public.channels USING btree (epg_channel_id);


--
-- Name: idx_channels_group; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_group ON public.channels USING btree ("group");


--
-- Name: idx_channels_group_id; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_group_id ON public.channels USING btree (group_id);


--
-- Name: idx_channels_import_batch; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_import_batch ON public.channels USING btree (import_batch_no);


--
-- Name: idx_channels_new; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_new ON public.channels USING btree (new);


--
-- Name: idx_channels_playlist_channel; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_playlist_channel ON public.channels USING btree (playlist_id, channel);


--
-- Name: idx_channels_playlist_enabled; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_playlist_enabled ON public.channels USING btree (playlist_id, enabled);


--
-- Name: idx_channels_playlist_enabled_vod; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_playlist_enabled_vod ON public.channels USING btree (playlist_id, enabled, is_vod);


--
-- Name: idx_channels_playlist_sort; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_playlist_sort ON public.channels USING btree (playlist_id, sort);


--
-- Name: idx_channels_stream_id; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_stream_id ON public.channels USING btree (stream_id);


--
-- Name: idx_channels_stream_id_custom; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_stream_id_custom ON public.channels USING btree (stream_id_custom);


--
-- Name: idx_channels_user_enabled_playlist; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_user_enabled_playlist ON public.channels USING btree (user_id, enabled, playlist_id);


--
-- Name: idx_channels_user_playlist; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_user_playlist ON public.channels USING btree (user_id, playlist_id);


--
-- Name: idx_channels_user_vod_enabled; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_channels_user_vod_enabled ON public.channels USING btree (user_id, is_vod, enabled);


--
-- Name: idx_epg_channels_epg_id; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_epg_channels_epg_id ON public.epg_channels USING btree (epg_id);


--
-- Name: idx_groups_playlist_enabled; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_groups_playlist_enabled ON public.groups USING btree (playlist_id, enabled);


--
-- Name: idx_groups_playlist_type; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_groups_playlist_type ON public.groups USING btree (playlist_id, type);


--
-- Name: idx_groups_user_playlist; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_groups_user_playlist ON public.groups USING btree (user_id, playlist_id);


--
-- Name: idx_profile_primary; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_profile_primary ON public.playlist_profiles USING btree (playlist_id, is_primary);


--
-- Name: idx_profile_selection; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_profile_selection ON public.playlist_profiles USING btree (playlist_id, enabled, priority);


--
-- Name: idx_series_category_id; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_series_category_id ON public.series USING btree (category_id);


--
-- Name: idx_series_user_playlist; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_series_user_playlist ON public.series USING btree (user_id, playlist_id);


--
-- Name: idx_source_playlist_vod; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX idx_source_playlist_vod ON public.channels USING btree (source_id, playlist_id, is_vod);


--
-- Name: idx_sync_logs_status_type; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX idx_sync_logs_status_type ON public.playlist_sync_status_logs USING btree (playlist_sync_status_id, type, status);


--
-- Name: jobs_queue_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX jobs_queue_index ON public.jobs USING btree (queue);


--
-- Name: media_requests_active_unique; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX media_requests_active_unique ON public.media_requests USING btree (playlist_auth_id, arr_integration_id, external_id, request_type) WHERE ((status)::text = ANY ((ARRAY['pending'::character varying, 'approved'::character varying])::text[]));


--
-- Name: media_server_integrations_playlist_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_server_integrations_playlist_id_index ON public.media_server_integrations USING btree (playlist_id);


--
-- Name: media_server_integrations_user_id_enabled_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_server_integrations_user_id_enabled_index ON public.media_server_integrations USING btree (user_id, enabled);


--
-- Name: media_source_matches_media_channel_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_source_matches_media_channel_id_index ON public.media_source_matches USING btree (media_channel_id);


--
-- Name: media_source_matches_media_episode_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_source_matches_media_episode_id_index ON public.media_source_matches USING btree (media_episode_id);


--
-- Name: media_source_matches_playlist_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_source_matches_playlist_id_index ON public.media_source_matches USING btree (playlist_id);


--
-- Name: network_content_chain_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX network_content_chain_id_index ON public.network_content USING btree (chain_id);


--
-- Name: network_content_contentable_type_contentable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX network_content_contentable_type_contentable_id_index ON public.network_content USING btree (contentable_type, contentable_id);


--
-- Name: network_programmes_contentable_type_contentable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX network_programmes_contentable_type_contentable_id_index ON public.network_programmes USING btree (contentable_type, contentable_id);


--
-- Name: network_programmes_schedule_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX network_programmes_schedule_idx ON public.network_programmes USING btree (network_id, start_time, end_time);


--
-- Name: notifications_notifiable_type_notifiable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX notifications_notifiable_type_notifiable_id_index ON public.notifications USING btree (notifiable_type, notifiable_id);


--
-- Name: participant_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX participant_index ON public.agent_conversation_messages USING btree (participant_type, participant_id);


--
-- Name: participant_updated_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX participant_updated_at_index ON public.agent_conversations USING btree (participant_type, participant_id, updated_at);


--
-- Name: personal_access_tokens_tokenable_type_tokenable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX personal_access_tokens_tokenable_type_tokenable_id_index ON public.personal_access_tokens USING btree (tokenable_type, tokenable_id);


--
-- Name: playlist_aliases_expires_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX playlist_aliases_expires_at_index ON public.playlist_aliases USING btree (expires_at);


--
-- Name: playlist_aliases_merged_playlist_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX playlist_aliases_merged_playlist_id_index ON public.playlist_aliases USING btree (merged_playlist_id);


--
-- Name: playlist_aliases_playlist_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX playlist_aliases_playlist_id_index ON public.playlist_aliases USING btree (playlist_id);


--
-- Name: playlist_aliases_priority_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX playlist_aliases_priority_index ON public.playlist_aliases USING btree (priority);


--
-- Name: playlist_auths_expires_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX playlist_auths_expires_at_index ON public.playlist_auths USING btree (expires_at);


--
-- Name: playlist_viewers_viewerable_type_viewerable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX playlist_viewers_viewerable_type_viewerable_id_index ON public.playlist_viewers USING btree (viewerable_type, viewerable_id);


--
-- Name: plugin_install_reviews_plugin_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX plugin_install_reviews_plugin_id_index ON public.plugin_install_reviews USING btree (plugin_id);


--
-- Name: plugin_install_reviews_status_scan_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX plugin_install_reviews_status_scan_idx ON public.plugin_install_reviews USING btree (status, scan_status);


--
-- Name: plugin_youtubearr_channels_extension_plugin_id_enabled_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX plugin_youtubearr_channels_extension_plugin_id_enabled_index ON public.plugin_youtubearr_channels USING btree (extension_plugin_id, enabled);


--
-- Name: pmpr_owner_pair_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX pmpr_owner_pair_idx ON public.provider_migration_plan_rows USING btree (user_id, source_playlist_id, target_playlist_id);


--
-- Name: processables_processable_type_processable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX processables_processable_type_processable_id_index ON public.processables USING btree (processable_type, processable_id);


--
-- Name: provider_migration_plan_rows_created_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX provider_migration_plan_rows_created_at_index ON public.provider_migration_plan_rows USING btree (created_at);


--
-- Name: provider_migration_plan_rows_session_key_bucket_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX provider_migration_plan_rows_session_key_bucket_index ON public.provider_migration_plan_rows USING btree (session_key, bucket);


--
-- Name: provider_migration_plan_rows_session_key_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX provider_migration_plan_rows_session_key_index ON public.provider_migration_plan_rows USING btree (session_key);


--
-- Name: push_device_tokens_notifiable_type_notifiable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX push_device_tokens_notifiable_type_notifiable_id_index ON public.push_device_tokens USING btree (notifiable_type, notifiable_id);


--
-- Name: queue_monitor_batch_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX queue_monitor_batch_id_index ON public.queue_monitor USING btree (batch_id);


--
-- Name: queue_monitor_created_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX queue_monitor_created_at_index ON public.queue_monitor USING btree (created_at);


--
-- Name: queue_monitor_failed_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX queue_monitor_failed_index ON public.queue_monitor USING btree (failed);


--
-- Name: queue_monitor_job_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX queue_monitor_job_id_index ON public.queue_monitor USING btree (job_id);


--
-- Name: queue_monitor_started_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX queue_monitor_started_at_index ON public.queue_monitor USING btree (started_at);


--
-- Name: rust_failed_jobs_connection_queue_failed_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX rust_failed_jobs_connection_queue_failed_at_index ON public.rust_failed_jobs USING btree (connection, queue, failed_at);


--
-- Name: series_aio_lookup_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX series_aio_lookup_index ON public.series USING btree (aio_integration_id, aio_item_id, aio_type);


--
-- Name: series_custom_playlist_custom_playlist_id_series_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX series_custom_playlist_custom_playlist_id_series_id_index ON public.series_custom_playlist USING btree (custom_playlist_id, series_id);


--
-- Name: series_failovers_series_failover_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX series_failovers_series_failover_id_index ON public.series_failovers USING btree (series_failover_id);


--
-- Name: series_playlist_tmdb_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX series_playlist_tmdb_idx ON public.series USING btree (playlist_id, tmdb_id);


--
-- Name: sessions_last_activity_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX sessions_last_activity_index ON public.sessions USING btree (last_activity);


--
-- Name: sessions_user_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX sessions_user_id_index ON public.sessions USING btree (user_id);


--
-- Name: shared_stream_clients_client_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_clients_client_id_index ON public.shared_stream_clients USING btree (client_id);


--
-- Name: shared_stream_clients_last_activity_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_clients_last_activity_at_index ON public.shared_stream_clients USING btree (last_activity_at);


--
-- Name: shared_stream_clients_stream_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_clients_stream_id_index ON public.shared_stream_clients USING btree (stream_id);


--
-- Name: shared_stream_clients_stream_id_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_clients_stream_id_status_index ON public.shared_stream_clients USING btree (stream_id, status);


--
-- Name: shared_stream_stats_recorded_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_stats_recorded_at_index ON public.shared_stream_stats USING btree (recorded_at);


--
-- Name: shared_stream_stats_stream_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_stats_stream_id_index ON public.shared_stream_stats USING btree (stream_id);


--
-- Name: shared_stream_stats_stream_id_recorded_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_stream_stats_stream_id_recorded_at_index ON public.shared_stream_stats USING btree (stream_id, recorded_at);


--
-- Name: shared_streams_last_client_activity_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_streams_last_client_activity_index ON public.shared_streams USING btree (last_client_activity);


--
-- Name: shared_streams_status_started_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX shared_streams_status_started_at_index ON public.shared_streams USING btree (status, started_at);


--
-- Name: stream_file_settings_user_id_type_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX stream_file_settings_user_id_type_index ON public.stream_file_settings USING btree (user_id, type);


--
-- Name: stream_watch_sessions_ended_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX stream_watch_sessions_ended_at_index ON public.stream_watch_sessions USING btree (ended_at);


--
-- Name: stream_watch_sessions_playlist_type_playlist_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX stream_watch_sessions_playlist_type_playlist_id_index ON public.stream_watch_sessions USING btree (playlist_type, playlist_id);


--
-- Name: stream_watch_sessions_proxy_client_id_proxy_stream_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX stream_watch_sessions_proxy_client_id_proxy_stream_id_index ON public.stream_watch_sessions USING btree (proxy_client_id, proxy_stream_id);


--
-- Name: stream_watch_sessions_user_id_started_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX stream_watch_sessions_user_id_started_at_index ON public.stream_watch_sessions USING btree (user_id, started_at);


--
-- Name: strm_current_path_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX strm_current_path_idx ON public.strm_file_mappings USING btree (current_path);


--
-- Name: strm_file_mappings_nfo_hash_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX strm_file_mappings_nfo_hash_index ON public.strm_file_mappings USING btree (nfo_hash);


--
-- Name: strm_file_mappings_syncable_type_syncable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX strm_file_mappings_syncable_type_syncable_id_index ON public.strm_file_mappings USING btree (syncable_type, syncable_id);


--
-- Name: strm_syncable_location_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX strm_syncable_location_idx ON public.strm_file_mappings USING btree (syncable_type, syncable_id, sync_location);


--
-- Name: sync_runs_created_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX sync_runs_created_at_index ON public.sync_runs USING btree (created_at);


--
-- Name: sync_runs_playlist_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX sync_runs_playlist_id_index ON public.sync_runs USING btree (playlist_id);


--
-- Name: sync_runs_status_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX sync_runs_status_index ON public.sync_runs USING btree (status);


--
-- Name: sync_runs_user_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX sync_runs_user_id_index ON public.sync_runs USING btree (user_id);


--
-- Name: taggables_taggable_type_taggable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX taggables_taggable_type_taggable_id_index ON public.taggables USING btree (taggable_type, taggable_id);


--
-- Name: tv_client_profiles_user_id_is_default_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX tv_client_profiles_user_id_is_default_index ON public.tv_client_profiles USING btree (user_id, is_default);


--
-- Name: tv_device_logs_tv_device_id_created_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX tv_device_logs_tv_device_id_created_at_index ON public.tv_device_logs USING btree (tv_device_id, created_at);


--
-- Name: tv_devices_last_seen_at_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX tv_devices_last_seen_at_index ON public.tv_devices USING btree (last_seen_at);


--
-- Name: tv_devices_notifiable_type_notifiable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX tv_devices_notifiable_type_notifiable_id_index ON public.tv_devices USING btree (notifiable_type, notifiable_id);


--
-- Name: tv_notifications_notifiable_type_notifiable_id_channel_read_at_; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX tv_notifications_notifiable_type_notifiable_id_channel_read_at_ ON public.tv_notifications USING btree (notifiable_type, notifiable_id, channel, read_at);


--
-- Name: tv_notifications_notifiable_type_notifiable_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX tv_notifications_notifiable_type_notifiable_id_index ON public.tv_notifications USING btree (notifiable_type, notifiable_id);


--
-- Name: users_oidc_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX users_oidc_id_index ON public.users USING btree (oidc_id);


--
-- Name: viewer_favorites_playlist_viewer_id_content_type_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX viewer_favorites_playlist_viewer_id_content_type_index ON public.viewer_favorites USING btree (playlist_viewer_id, content_type);


--
-- Name: viewer_favorites_viewer_imdb_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX viewer_favorites_viewer_imdb_index ON public.viewer_favorites USING btree (playlist_viewer_id, imdb_id);


--
-- Name: viewer_watch_progress_playlist_viewer_id_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX viewer_watch_progress_playlist_viewer_id_index ON public.viewer_watch_progress USING btree (playlist_viewer_id);


--
-- Name: viewer_watch_progress_relink_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX viewer_watch_progress_relink_idx ON public.viewer_watch_progress USING btree (playlist_viewer_id, content_type, tmdb_id);


--
-- Name: watch_history_integrations_user_id_enabled_index; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX watch_history_integrations_user_id_enabled_index ON public.watch_history_integrations USING btree (user_id, enabled);


--
-- Name: epgs 1; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epgs
    ADD CONSTRAINT "1" FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE SET NULL;


--
-- Name: aed_profiles aed_profiles_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.aed_profiles
    ADD CONSTRAINT aed_profiles_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: aio_streams_match_profiles aio_streams_match_profiles_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.aio_streams_match_profiles
    ADD CONSTRAINT aio_streams_match_profiles_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: arr_cache_movies arr_cache_movies_arr_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_cache_movies
    ADD CONSTRAINT arr_cache_movies_arr_integration_id_foreign FOREIGN KEY (arr_integration_id) REFERENCES public.arr_integrations(id) ON DELETE CASCADE;


--
-- Name: arr_integrations arr_integrations_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_integrations
    ADD CONSTRAINT arr_integrations_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: arr_queue_events arr_queue_events_arr_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_queue_events
    ADD CONSTRAINT arr_queue_events_arr_integration_id_foreign FOREIGN KEY (arr_integration_id) REFERENCES public.arr_integrations(id) ON DELETE CASCADE;


--
-- Name: arr_queue_events arr_queue_events_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.arr_queue_events
    ADD CONSTRAINT arr_queue_events_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: authenticatables authenticatables_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authenticatables
    ADD CONSTRAINT authenticatables_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: bouquet_playlist_alias bouquet_playlist_alias_bouquet_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquet_playlist_alias
    ADD CONSTRAINT bouquet_playlist_alias_bouquet_id_foreign FOREIGN KEY (bouquet_id) REFERENCES public.bouquets(id) ON DELETE CASCADE;


--
-- Name: bouquet_playlist_alias bouquet_playlist_alias_playlist_alias_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquet_playlist_alias
    ADD CONSTRAINT bouquet_playlist_alias_playlist_alias_id_foreign FOREIGN KEY (playlist_alias_id) REFERENCES public.playlist_aliases(id) ON DELETE CASCADE;


--
-- Name: bouquets bouquets_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON DELETE CASCADE;


--
-- Name: bouquets bouquets_merged_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON DELETE CASCADE;


--
-- Name: bouquets bouquets_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: bouquets bouquets_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.bouquets
    ADD CONSTRAINT bouquets_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: cached_content_file_dynamic_groups cached_content_file_dynamic_groups_cached_content_file_id_forei; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_file_dynamic_groups
    ADD CONSTRAINT cached_content_file_dynamic_groups_cached_content_file_id_forei FOREIGN KEY (cached_content_file_id) REFERENCES public.cached_content_files(id) ON DELETE CASCADE;


--
-- Name: cached_content_file_dynamic_groups cached_content_file_dynamic_groups_dynamic_group_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_file_dynamic_groups
    ADD CONSTRAINT cached_content_file_dynamic_groups_dynamic_group_id_foreign FOREIGN KEY (dynamic_group_id) REFERENCES public.dynamic_groups(id) ON DELETE CASCADE;


--
-- Name: cached_content_files cached_content_files_arr_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files
    ADD CONSTRAINT cached_content_files_arr_integration_id_foreign FOREIGN KEY (arr_integration_id) REFERENCES public.arr_integrations(id) ON DELETE SET NULL;


--
-- Name: cached_content_files cached_content_files_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files
    ADD CONSTRAINT cached_content_files_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE SET NULL;


--
-- Name: cached_content_files cached_content_files_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.cached_content_files
    ADD CONSTRAINT cached_content_files_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: categories categories_parent_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_parent_id_foreign FOREIGN KEY (parent_id) REFERENCES public.categories(id) ON DELETE SET NULL;


--
-- Name: categories categories_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: categories categories_stream_file_setting_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_stream_file_setting_id_foreign FOREIGN KEY (stream_file_setting_id) REFERENCES public.stream_file_settings(id) ON DELETE SET NULL;


--
-- Name: categories categories_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_custom_playlist channel_custom_playlist_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_custom_playlist
    ADD CONSTRAINT channel_custom_playlist_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_custom_playlist channel_custom_playlist_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_custom_playlist
    ADD CONSTRAINT channel_custom_playlist_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_failovers channel_failovers_channel_failover_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_failovers
    ADD CONSTRAINT channel_failovers_channel_failover_id_foreign FOREIGN KEY (channel_failover_id) REFERENCES public.channels(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_failovers channel_failovers_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_failovers
    ADD CONSTRAINT channel_failovers_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_failovers channel_failovers_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_failovers
    ADD CONSTRAINT channel_failovers_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_scrubber_log_channels channel_scrubber_log_channels_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_log_channels
    ADD CONSTRAINT channel_scrubber_log_channels_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: channel_scrubber_log_channels channel_scrubber_log_channels_channel_scrubber_log_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_log_channels
    ADD CONSTRAINT channel_scrubber_log_channels_channel_scrubber_log_id_foreign FOREIGN KEY (channel_scrubber_log_id) REFERENCES public.channel_scrubber_logs(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_scrubber_logs channel_scrubber_logs_channel_scrubber_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_logs
    ADD CONSTRAINT channel_scrubber_logs_channel_scrubber_id_foreign FOREIGN KEY (channel_scrubber_id) REFERENCES public.channel_scrubbers(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_scrubber_logs channel_scrubber_logs_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_logs
    ADD CONSTRAINT channel_scrubber_logs_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: channel_scrubber_logs channel_scrubber_logs_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubber_logs
    ADD CONSTRAINT channel_scrubber_logs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channel_scrubbers channel_scrubbers_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubbers
    ADD CONSTRAINT channel_scrubbers_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: channel_scrubbers channel_scrubbers_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channel_scrubbers
    ADD CONSTRAINT channel_scrubbers_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channels channels_aed_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_aed_profile_id_foreign FOREIGN KEY (aed_profile_id) REFERENCES public.aed_profiles(id) ON DELETE SET NULL;


--
-- Name: channels channels_aio_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_aio_integration_id_foreign FOREIGN KEY (aio_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE SET NULL;


--
-- Name: channels channels_catchup_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_catchup_channel_id_foreign FOREIGN KEY (catchup_channel_id) REFERENCES public.channels(id) ON DELETE SET NULL NOT VALID;


--
-- Name: channels channels_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channels channels_dvr_recording_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_dvr_recording_id_foreign FOREIGN KEY (dvr_recording_id) REFERENCES public.dvr_recordings(id) ON DELETE SET NULL;


--
-- Name: channels channels_epg_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_epg_channel_id_foreign FOREIGN KEY (epg_channel_id) REFERENCES public.epg_channels(id) ON UPDATE SET NULL ON DELETE SET NULL;


--
-- Name: channels channels_group_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_group_id_foreign FOREIGN KEY (group_id) REFERENCES public.groups(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channels channels_network_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_network_id_foreign FOREIGN KEY (network_id) REFERENCES public.networks(id) ON DELETE SET NULL;


--
-- Name: channels channels_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: channels channels_stream_file_setting_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_stream_file_setting_id_foreign FOREIGN KEY (stream_file_setting_id) REFERENCES public.stream_file_settings(id) ON DELETE SET NULL;


--
-- Name: channels channels_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_stream_profile_id_foreign FOREIGN KEY (stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: channels channels_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.channels
    ADD CONSTRAINT channels_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: copilot_audit_logs copilot_audit_logs_conversation_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_audit_logs
    ADD CONSTRAINT copilot_audit_logs_conversation_id_foreign FOREIGN KEY (conversation_id) REFERENCES public.copilot_conversations(id) ON DELETE SET NULL;


--
-- Name: copilot_messages copilot_messages_conversation_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_messages
    ADD CONSTRAINT copilot_messages_conversation_id_foreign FOREIGN KEY (conversation_id) REFERENCES public.copilot_conversations(id) ON DELETE CASCADE;


--
-- Name: copilot_token_usages copilot_token_usages_conversation_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_token_usages
    ADD CONSTRAINT copilot_token_usages_conversation_id_foreign FOREIGN KEY (conversation_id) REFERENCES public.copilot_conversations(id) ON DELETE SET NULL;


--
-- Name: copilot_tool_calls copilot_tool_calls_message_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.copilot_tool_calls
    ADD CONSTRAINT copilot_tool_calls_message_id_foreign FOREIGN KEY (message_id) REFERENCES public.copilot_messages(id) ON DELETE CASCADE;


--
-- Name: custom_playlists custom_playlists_aiostreams_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists
    ADD CONSTRAINT custom_playlists_aiostreams_integration_id_foreign FOREIGN KEY (aiostreams_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE SET NULL;


--
-- Name: custom_playlists custom_playlists_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists
    ADD CONSTRAINT custom_playlists_stream_profile_id_foreign FOREIGN KEY (stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: custom_playlists custom_playlists_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists
    ADD CONSTRAINT custom_playlists_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: custom_playlists custom_playlists_vod_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.custom_playlists
    ADD CONSTRAINT custom_playlists_vod_stream_profile_id_foreign FOREIGN KEY (vod_stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: device_authorizations device_authorizations_approved_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.device_authorizations
    ADD CONSTRAINT device_authorizations_approved_by_user_id_foreign FOREIGN KEY (approved_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: device_authorizations device_authorizations_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.device_authorizations
    ADD CONSTRAINT device_authorizations_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE SET NULL;


--
-- Name: dvr_recording_rules dvr_recording_rules_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: dvr_recording_rules dvr_recording_rules_dvr_setting_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_dvr_setting_id_foreign FOREIGN KEY (dvr_setting_id) REFERENCES public.dvr_settings(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: dvr_recording_rules dvr_recording_rules_epg_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_epg_channel_id_foreign FOREIGN KEY (epg_channel_id) REFERENCES public.epg_channels(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: dvr_recording_rules dvr_recording_rules_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: dvr_recording_rules dvr_recording_rules_source_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_source_channel_id_foreign FOREIGN KEY (source_channel_id) REFERENCES public.channels(id) ON DELETE SET NULL;


--
-- Name: dvr_recording_rules dvr_recording_rules_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recording_rules
    ADD CONSTRAINT dvr_recording_rules_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: dvr_recordings dvr_recordings_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: dvr_recordings dvr_recordings_dvr_recording_rule_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_dvr_recording_rule_id_foreign FOREIGN KEY (dvr_recording_rule_id) REFERENCES public.dvr_recording_rules(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: dvr_recordings dvr_recordings_dvr_setting_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_dvr_setting_id_foreign FOREIGN KEY (dvr_setting_id) REFERENCES public.dvr_settings(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: dvr_recordings dvr_recordings_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON UPDATE CASCADE ON DELETE SET NULL;


--
-- Name: dvr_recordings dvr_recordings_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_recordings
    ADD CONSTRAINT dvr_recordings_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: dvr_settings dvr_settings_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_settings
    ADD CONSTRAINT dvr_settings_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON DELETE CASCADE;


--
-- Name: dvr_settings dvr_settings_merged_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_settings
    ADD CONSTRAINT dvr_settings_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON DELETE CASCADE;


--
-- Name: dvr_settings dvr_settings_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_settings
    ADD CONSTRAINT dvr_settings_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: dvr_settings dvr_settings_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dvr_settings
    ADD CONSTRAINT dvr_settings_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: dynamic_group_item_snapshots dynamic_group_item_snapshots_dynamic_group_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_item_snapshots
    ADD CONSTRAINT dynamic_group_item_snapshots_dynamic_group_id_foreign FOREIGN KEY (dynamic_group_id) REFERENCES public.dynamic_groups(id) ON DELETE CASCADE;


--
-- Name: dynamic_group_item_snapshots dynamic_group_item_snapshots_sync_run_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_item_snapshots
    ADD CONSTRAINT dynamic_group_item_snapshots_sync_run_id_foreign FOREIGN KEY (sync_run_id) REFERENCES public.sync_runs(id) ON DELETE SET NULL;


--
-- Name: dynamic_group_items dynamic_group_items_dynamic_group_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_group_items
    ADD CONSTRAINT dynamic_group_items_dynamic_group_id_foreign FOREIGN KEY (dynamic_group_id) REFERENCES public.dynamic_groups(id) ON DELETE CASCADE;


--
-- Name: dynamic_groups dynamic_groups_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_groups
    ADD CONSTRAINT dynamic_groups_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: dynamic_groups dynamic_groups_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dynamic_groups
    ADD CONSTRAINT dynamic_groups_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: emby_library_mappings emby_library_mappings_media_server_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.emby_library_mappings
    ADD CONSTRAINT emby_library_mappings_media_server_integration_id_foreign FOREIGN KEY (media_server_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE CASCADE;


--
-- Name: emby_library_mappings emby_library_mappings_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.emby_library_mappings
    ADD CONSTRAINT emby_library_mappings_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: epg_channels epg_channels_epg_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_channels
    ADD CONSTRAINT epg_channels_epg_id_foreign FOREIGN KEY (epg_id) REFERENCES public.epgs(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: epg_channels epg_channels_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_channels
    ADD CONSTRAINT epg_channels_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: epg_map_candidates epg_map_candidates_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_map_candidates
    ADD CONSTRAINT epg_map_candidates_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON DELETE CASCADE;


--
-- Name: epg_map_candidates epg_map_candidates_epg_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_map_candidates
    ADD CONSTRAINT epg_map_candidates_epg_channel_id_foreign FOREIGN KEY (epg_channel_id) REFERENCES public.epg_channels(id) ON DELETE SET NULL;


--
-- Name: epg_map_candidates epg_map_candidates_epg_map_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_map_candidates
    ADD CONSTRAINT epg_map_candidates_epg_map_id_foreign FOREIGN KEY (epg_map_id) REFERENCES public.epg_maps(id) ON DELETE CASCADE;


--
-- Name: epg_maps epg_maps_epg_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_maps
    ADD CONSTRAINT epg_maps_epg_id_foreign FOREIGN KEY (epg_id) REFERENCES public.epgs(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: epg_maps epg_maps_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_maps
    ADD CONSTRAINT epg_maps_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE SET NULL;


--
-- Name: epg_maps epg_maps_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_maps
    ADD CONSTRAINT epg_maps_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: epg_programmes epg_programmes_epg_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epg_programmes
    ADD CONSTRAINT epg_programmes_epg_id_foreign FOREIGN KEY (epg_id) REFERENCES public.epgs(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: epgs epgs_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.epgs
    ADD CONSTRAINT epgs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episode_failovers episode_failovers_episode_failover_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episode_failovers
    ADD CONSTRAINT episode_failovers_episode_failover_id_foreign FOREIGN KEY (episode_failover_id) REFERENCES public.episodes(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episode_failovers episode_failovers_episode_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episode_failovers
    ADD CONSTRAINT episode_failovers_episode_id_foreign FOREIGN KEY (episode_id) REFERENCES public.episodes(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episode_failovers episode_failovers_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episode_failovers
    ADD CONSTRAINT episode_failovers_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episodes episodes_dvr_recording_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_dvr_recording_id_foreign FOREIGN KEY (dvr_recording_id) REFERENCES public.dvr_recordings(id) ON DELETE SET NULL;


--
-- Name: episodes episodes_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episodes episodes_season_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_season_id_foreign FOREIGN KEY (season_id) REFERENCES public.seasons(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episodes episodes_series_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_series_id_foreign FOREIGN KEY (series_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: episodes episodes_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.episodes
    ADD CONSTRAINT episodes_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: exports exports_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.exports
    ADD CONSTRAINT exports_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: extension_plugin_run_logs extension_plugin_run_logs_extension_plugin_run_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_run_logs
    ADD CONSTRAINT extension_plugin_run_logs_extension_plugin_run_id_foreign FOREIGN KEY (extension_plugin_run_id) REFERENCES public.extension_plugin_runs(id) ON DELETE CASCADE;


--
-- Name: extension_plugin_runs extension_plugin_runs_extension_plugin_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_runs
    ADD CONSTRAINT extension_plugin_runs_extension_plugin_id_foreign FOREIGN KEY (extension_plugin_id) REFERENCES public.extension_plugins(id) ON DELETE CASCADE;


--
-- Name: extension_plugin_runs extension_plugin_runs_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugin_runs
    ADD CONSTRAINT extension_plugin_runs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: extension_plugins extension_plugins_blocked_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugins
    ADD CONSTRAINT extension_plugins_blocked_by_user_id_foreign FOREIGN KEY (blocked_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: extension_plugins extension_plugins_trusted_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.extension_plugins
    ADD CONSTRAINT extension_plugins_trusted_by_user_id_foreign FOREIGN KEY (trusted_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: failed_import_rows failed_import_rows_import_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.failed_import_rows
    ADD CONSTRAINT failed_import_rows_import_id_foreign FOREIGN KEY (import_id) REFERENCES public.imports(id) ON DELETE CASCADE;


--
-- Name: groups groups_aed_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_aed_profile_id_foreign FOREIGN KEY (aed_profile_id) REFERENCES public.aed_profiles(id) ON DELETE SET NULL;


--
-- Name: groups groups_parent_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_parent_id_foreign FOREIGN KEY (parent_id) REFERENCES public.groups(id) ON DELETE SET NULL;


--
-- Name: groups groups_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: groups groups_stream_file_setting_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_stream_file_setting_id_foreign FOREIGN KEY (stream_file_setting_id) REFERENCES public.stream_file_settings(id) ON DELETE SET NULL;


--
-- Name: groups groups_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_stream_profile_id_foreign FOREIGN KEY (stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: groups groups_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.groups
    ADD CONSTRAINT groups_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: imports imports_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.imports
    ADD CONSTRAINT imports_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: media_requests media_requests_arr_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_requests
    ADD CONSTRAINT media_requests_arr_integration_id_foreign FOREIGN KEY (arr_integration_id) REFERENCES public.arr_integrations(id) ON DELETE CASCADE;


--
-- Name: media_requests media_requests_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_requests
    ADD CONSTRAINT media_requests_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE CASCADE;


--
-- Name: media_requests media_requests_reviewed_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_requests
    ADD CONSTRAINT media_requests_reviewed_by_user_id_foreign FOREIGN KEY (reviewed_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: media_server_integrations media_server_integrations_aiostreams_movie_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_server_integrations
    ADD CONSTRAINT media_server_integrations_aiostreams_movie_profile_id_foreign FOREIGN KEY (aiostreams_movie_profile_id) REFERENCES public.aio_streams_match_profiles(id) ON DELETE SET NULL;


--
-- Name: media_server_integrations media_server_integrations_aiostreams_series_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_server_integrations
    ADD CONSTRAINT media_server_integrations_aiostreams_series_profile_id_foreign FOREIGN KEY (aiostreams_series_profile_id) REFERENCES public.aio_streams_match_profiles(id) ON DELETE SET NULL;


--
-- Name: media_server_integrations media_server_integrations_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_server_integrations
    ADD CONSTRAINT media_server_integrations_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE SET NULL;


--
-- Name: media_server_integrations media_server_integrations_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_server_integrations
    ADD CONSTRAINT media_server_integrations_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: media_source_matches media_source_matches_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_channel_id_foreign FOREIGN KEY (channel_id) REFERENCES public.channels(id) ON DELETE CASCADE;


--
-- Name: media_source_matches media_source_matches_episode_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_episode_id_foreign FOREIGN KEY (episode_id) REFERENCES public.episodes(id) ON DELETE CASCADE;


--
-- Name: media_source_matches media_source_matches_media_channel_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_media_channel_id_foreign FOREIGN KEY (media_channel_id) REFERENCES public.channels(id) ON DELETE CASCADE;


--
-- Name: media_source_matches media_source_matches_media_episode_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_media_episode_id_foreign FOREIGN KEY (media_episode_id) REFERENCES public.episodes(id) ON DELETE CASCADE;


--
-- Name: media_source_matches media_source_matches_media_server_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_media_server_integration_id_foreign FOREIGN KEY (media_server_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE CASCADE;


--
-- Name: media_source_matches media_source_matches_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_source_matches
    ADD CONSTRAINT media_source_matches_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: merged_epg_epg merged_epg_epg_epg_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_epg_epg
    ADD CONSTRAINT merged_epg_epg_epg_id_foreign FOREIGN KEY (epg_id) REFERENCES public.epgs(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: merged_epg_epg merged_epg_epg_merged_epg_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_epg_epg
    ADD CONSTRAINT merged_epg_epg_merged_epg_id_foreign FOREIGN KEY (merged_epg_id) REFERENCES public.epgs(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: merged_playlist_playlist merged_playlist_playlist_merged_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlist_playlist
    ADD CONSTRAINT merged_playlist_playlist_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: merged_playlist_playlist merged_playlist_playlist_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlist_playlist
    ADD CONSTRAINT merged_playlist_playlist_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: merged_playlists merged_playlists_aiostreams_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists
    ADD CONSTRAINT merged_playlists_aiostreams_integration_id_foreign FOREIGN KEY (aiostreams_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE SET NULL;


--
-- Name: merged_playlists merged_playlists_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists
    ADD CONSTRAINT merged_playlists_stream_profile_id_foreign FOREIGN KEY (stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: merged_playlists merged_playlists_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists
    ADD CONSTRAINT merged_playlists_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: merged_playlists merged_playlists_vod_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.merged_playlists
    ADD CONSTRAINT merged_playlists_vod_stream_profile_id_foreign FOREIGN KEY (vod_stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: network_content network_content_network_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_content
    ADD CONSTRAINT network_content_network_id_foreign FOREIGN KEY (network_id) REFERENCES public.networks(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: network_programmes network_programmes_network_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.network_programmes
    ADD CONSTRAINT network_programmes_network_id_foreign FOREIGN KEY (network_id) REFERENCES public.networks(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: networks networks_media_server_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.networks
    ADD CONSTRAINT networks_media_server_integration_id_foreign FOREIGN KEY (media_server_integration_id) REFERENCES public.media_server_integrations(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: networks networks_network_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.networks
    ADD CONSTRAINT networks_network_playlist_id_foreign FOREIGN KEY (network_playlist_id) REFERENCES public.playlists(id) ON DELETE SET NULL;


--
-- Name: networks networks_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.networks
    ADD CONSTRAINT networks_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_aliases playlist_aliases_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON DELETE SET NULL;


--
-- Name: playlist_aliases playlist_aliases_merged_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON DELETE SET NULL;


--
-- Name: playlist_aliases playlist_aliases_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE SET NULL;


--
-- Name: playlist_aliases playlist_aliases_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_stream_profile_id_foreign FOREIGN KEY (stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: playlist_aliases playlist_aliases_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: playlist_aliases playlist_aliases_vod_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_aliases
    ADD CONSTRAINT playlist_aliases_vod_stream_profile_id_foreign FOREIGN KEY (vod_stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: playlist_auth_watch_history_integration playlist_auth_watch_history_integration_playlist_auth_id_foreig; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auth_watch_history_integration
    ADD CONSTRAINT playlist_auth_watch_history_integration_playlist_auth_id_foreig FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE CASCADE;


--
-- Name: playlist_auth_watch_history_integration playlist_auth_watch_history_integration_watch_history_integrati; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auth_watch_history_integration
    ADD CONSTRAINT playlist_auth_watch_history_integration_watch_history_integrati FOREIGN KEY (watch_history_integration_id) REFERENCES public.watch_history_integrations(id) ON DELETE CASCADE;


--
-- Name: playlist_auths playlist_auths_tv_client_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auths
    ADD CONSTRAINT playlist_auths_tv_client_profile_id_foreign FOREIGN KEY (tv_client_profile_id) REFERENCES public.tv_client_profiles(id) ON DELETE SET NULL;


--
-- Name: playlist_auths playlist_auths_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_auths
    ADD CONSTRAINT playlist_auths_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_profiles playlist_profiles_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_profiles
    ADD CONSTRAINT playlist_profiles_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: playlist_profiles playlist_profiles_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_profiles
    ADD CONSTRAINT playlist_profiles_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: playlist_request_settings playlist_request_settings_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON DELETE CASCADE;


--
-- Name: playlist_request_settings playlist_request_settings_merged_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON DELETE CASCADE;


--
-- Name: playlist_request_settings playlist_request_settings_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: playlist_request_settings playlist_request_settings_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_request_settings
    ADD CONSTRAINT playlist_request_settings_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: playlist_sync_status_logs playlist_sync_status_logs_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_status_logs
    ADD CONSTRAINT playlist_sync_status_logs_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_sync_status_logs playlist_sync_status_logs_playlist_sync_status_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_status_logs
    ADD CONSTRAINT playlist_sync_status_logs_playlist_sync_status_id_foreign FOREIGN KEY (playlist_sync_status_id) REFERENCES public.playlist_sync_statuses(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_sync_status_logs playlist_sync_status_logs_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_status_logs
    ADD CONSTRAINT playlist_sync_status_logs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_sync_statuses playlist_sync_statuses_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_statuses
    ADD CONSTRAINT playlist_sync_statuses_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_sync_statuses playlist_sync_statuses_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_sync_statuses
    ADD CONSTRAINT playlist_sync_statuses_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlist_viewers playlist_viewers_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlist_viewers
    ADD CONSTRAINT playlist_viewers_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE SET NULL;


--
-- Name: playlists playlists_aiostreams_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists
    ADD CONSTRAINT playlists_aiostreams_integration_id_foreign FOREIGN KEY (aiostreams_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE SET NULL;


--
-- Name: playlists playlists_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists
    ADD CONSTRAINT playlists_stream_profile_id_foreign FOREIGN KEY (stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: playlists playlists_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists
    ADD CONSTRAINT playlists_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: playlists playlists_vod_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.playlists
    ADD CONSTRAINT playlists_vod_stream_profile_id_foreign FOREIGN KEY (vod_stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: plugin_install_reviews plugin_install_reviews_approved_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_install_reviews
    ADD CONSTRAINT plugin_install_reviews_approved_by_user_id_foreign FOREIGN KEY (approved_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: plugin_install_reviews plugin_install_reviews_created_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_install_reviews
    ADD CONSTRAINT plugin_install_reviews_created_by_user_id_foreign FOREIGN KEY (created_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: plugin_install_reviews plugin_install_reviews_extension_plugin_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_install_reviews
    ADD CONSTRAINT plugin_install_reviews_extension_plugin_id_foreign FOREIGN KEY (extension_plugin_id) REFERENCES public.extension_plugins(id) ON DELETE SET NULL;


--
-- Name: plugin_install_reviews plugin_install_reviews_rejected_by_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_install_reviews
    ADD CONSTRAINT plugin_install_reviews_rejected_by_user_id_foreign FOREIGN KEY (rejected_by_user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: plugin_youtubearr_channels plugin_youtubearr_channels_extension_plugin_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_youtubearr_channels
    ADD CONSTRAINT plugin_youtubearr_channels_extension_plugin_id_foreign FOREIGN KEY (extension_plugin_id) REFERENCES public.extension_plugins(id) ON DELETE CASCADE;


--
-- Name: post_process_logs post_process_logs_post_process_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.post_process_logs
    ADD CONSTRAINT post_process_logs_post_process_id_foreign FOREIGN KEY (post_process_id) REFERENCES public.post_processes(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: post_processes post_processes_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.post_processes
    ADD CONSTRAINT post_processes_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: processables processables_post_process_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.processables
    ADD CONSTRAINT processables_post_process_id_foreign FOREIGN KEY (post_process_id) REFERENCES public.post_processes(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: push_device_tokens push_device_tokens_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.push_device_tokens
    ADD CONSTRAINT push_device_tokens_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE CASCADE;


--
-- Name: seasons seasons_category_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.seasons
    ADD CONSTRAINT seasons_category_id_foreign FOREIGN KEY (category_id) REFERENCES public.categories(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: seasons seasons_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.seasons
    ADD CONSTRAINT seasons_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: seasons seasons_series_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.seasons
    ADD CONSTRAINT seasons_series_id_foreign FOREIGN KEY (series_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: seasons seasons_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.seasons
    ADD CONSTRAINT seasons_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series series_aio_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_aio_integration_id_foreign FOREIGN KEY (aio_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE SET NULL;


--
-- Name: series series_category_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_category_id_foreign FOREIGN KEY (category_id) REFERENCES public.categories(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series_custom_playlist series_custom_playlist_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_custom_playlist
    ADD CONSTRAINT series_custom_playlist_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series_custom_playlist series_custom_playlist_series_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_custom_playlist
    ADD CONSTRAINT series_custom_playlist_series_id_foreign FOREIGN KEY (series_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series_failovers series_failovers_series_failover_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_failovers
    ADD CONSTRAINT series_failovers_series_failover_id_foreign FOREIGN KEY (series_failover_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series_failovers series_failovers_series_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_failovers
    ADD CONSTRAINT series_failovers_series_id_foreign FOREIGN KEY (series_id) REFERENCES public.series(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series_failovers series_failovers_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series_failovers
    ADD CONSTRAINT series_failovers_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series series_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: series series_stream_file_setting_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_stream_file_setting_id_foreign FOREIGN KEY (stream_file_setting_id) REFERENCES public.stream_file_settings(id) ON DELETE SET NULL;


--
-- Name: series series_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.series
    ADD CONSTRAINT series_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: shared_stream_clients shared_stream_clients_stream_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_clients
    ADD CONSTRAINT shared_stream_clients_stream_id_foreign FOREIGN KEY (stream_id) REFERENCES public.shared_streams(stream_id) ON DELETE CASCADE;


--
-- Name: shared_stream_stats shared_stream_stats_stream_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.shared_stream_stats
    ADD CONSTRAINT shared_stream_stats_stream_id_foreign FOREIGN KEY (stream_id) REFERENCES public.shared_streams(stream_id) ON DELETE CASCADE;


--
-- Name: short_url_visits short_url_visits_short_url_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.short_url_visits
    ADD CONSTRAINT short_url_visits_short_url_id_foreign FOREIGN KEY (short_url_id) REFERENCES public.short_urls(id) ON DELETE CASCADE;


--
-- Name: source_categories source_categories_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_categories
    ADD CONSTRAINT source_categories_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: source_groups source_groups_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_groups
    ADD CONSTRAINT source_groups_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: stream_file_settings stream_file_settings_media_server_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_file_settings
    ADD CONSTRAINT stream_file_settings_media_server_integration_id_foreign FOREIGN KEY (media_server_integration_id) REFERENCES public.media_server_integrations(id) ON DELETE SET NULL;


--
-- Name: stream_file_settings stream_file_settings_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_file_settings
    ADD CONSTRAINT stream_file_settings_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: stream_profiles stream_profiles_else_stream_profile_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_profiles
    ADD CONSTRAINT stream_profiles_else_stream_profile_id_foreign FOREIGN KEY (else_stream_profile_id) REFERENCES public.stream_profiles(id) ON DELETE SET NULL;


--
-- Name: stream_profiles stream_profiles_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_profiles
    ADD CONSTRAINT stream_profiles_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON UPDATE CASCADE ON DELETE CASCADE;


--
-- Name: stream_watch_sessions stream_watch_sessions_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_watch_sessions
    ADD CONSTRAINT stream_watch_sessions_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE SET NULL;


--
-- Name: stream_watch_sessions stream_watch_sessions_playlist_viewer_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_watch_sessions
    ADD CONSTRAINT stream_watch_sessions_playlist_viewer_id_foreign FOREIGN KEY (playlist_viewer_id) REFERENCES public.playlist_viewers(id) ON DELETE SET NULL;


--
-- Name: stream_watch_sessions stream_watch_sessions_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.stream_watch_sessions
    ADD CONSTRAINT stream_watch_sessions_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: sync_runs sync_runs_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sync_runs
    ADD CONSTRAINT sync_runs_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: sync_runs sync_runs_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sync_runs
    ADD CONSTRAINT sync_runs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE SET NULL;


--
-- Name: table_column_preferences table_column_preferences_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.table_column_preferences
    ADD CONSTRAINT table_column_preferences_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: taggables taggables_tag_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.taggables
    ADD CONSTRAINT taggables_tag_id_foreign FOREIGN KEY (tag_id) REFERENCES public.tags(id) ON DELETE CASCADE;


--
-- Name: tv_client_profiles tv_client_profiles_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_client_profiles
    ADD CONSTRAINT tv_client_profiles_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: tv_device_logs tv_device_logs_tv_device_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_device_logs
    ADD CONSTRAINT tv_device_logs_tv_device_id_foreign FOREIGN KEY (tv_device_id) REFERENCES public.tv_devices(id) ON DELETE CASCADE;


--
-- Name: tv_devices tv_devices_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_devices
    ADD CONSTRAINT tv_devices_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE SET NULL;


--
-- Name: tv_home_screens tv_home_screens_custom_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_custom_playlist_id_foreign FOREIGN KEY (custom_playlist_id) REFERENCES public.custom_playlists(id) ON DELETE CASCADE;


--
-- Name: tv_home_screens tv_home_screens_merged_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_merged_playlist_id_foreign FOREIGN KEY (merged_playlist_id) REFERENCES public.merged_playlists(id) ON DELETE CASCADE;


--
-- Name: tv_home_screens tv_home_screens_playlist_alias_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_playlist_alias_id_foreign FOREIGN KEY (playlist_alias_id) REFERENCES public.playlist_aliases(id) ON DELETE CASCADE;


--
-- Name: tv_home_screens tv_home_screens_playlist_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_playlist_id_foreign FOREIGN KEY (playlist_id) REFERENCES public.playlists(id) ON DELETE CASCADE;


--
-- Name: tv_home_screens tv_home_screens_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_home_screens
    ADD CONSTRAINT tv_home_screens_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: tv_notification_reads tv_notification_reads_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notification_reads
    ADD CONSTRAINT tv_notification_reads_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE CASCADE;


--
-- Name: tv_notification_reads tv_notification_reads_tv_notification_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notification_reads
    ADD CONSTRAINT tv_notification_reads_tv_notification_id_foreign FOREIGN KEY (tv_notification_id) REFERENCES public.tv_notifications(id) ON DELETE CASCADE;


--
-- Name: tv_notifications tv_notifications_playlist_auth_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.tv_notifications
    ADD CONSTRAINT tv_notifications_playlist_auth_id_foreign FOREIGN KEY (playlist_auth_id) REFERENCES public.playlist_auths(id) ON DELETE CASCADE;


--
-- Name: viewer_favorites viewer_favorites_playlist_viewer_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_favorites
    ADD CONSTRAINT viewer_favorites_playlist_viewer_id_foreign FOREIGN KEY (playlist_viewer_id) REFERENCES public.playlist_viewers(id) ON DELETE CASCADE;


--
-- Name: viewer_sports_follows viewer_sports_follows_playlist_viewer_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_sports_follows
    ADD CONSTRAINT viewer_sports_follows_playlist_viewer_id_foreign FOREIGN KEY (playlist_viewer_id) REFERENCES public.playlist_viewers(id) ON DELETE CASCADE;


--
-- Name: viewer_watch_progress viewer_watch_progress_playlist_viewer_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.viewer_watch_progress
    ADD CONSTRAINT viewer_watch_progress_playlist_viewer_id_foreign FOREIGN KEY (playlist_viewer_id) REFERENCES public.playlist_viewers(id) ON DELETE CASCADE;


--
-- Name: watch_history_integrations watch_history_integrations_user_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_integrations
    ADD CONSTRAINT watch_history_integrations_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;


--
-- Name: watch_history_sync_states watch_history_sync_states_viewer_watch_progress_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_sync_states
    ADD CONSTRAINT watch_history_sync_states_viewer_watch_progress_id_foreign FOREIGN KEY (viewer_watch_progress_id) REFERENCES public.viewer_watch_progress(id) ON DELETE CASCADE;


--
-- Name: watch_history_sync_states watch_history_sync_states_watch_history_integration_id_foreign; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.watch_history_sync_states
    ADD CONSTRAINT watch_history_sync_states_watch_history_integration_id_foreign FOREIGN KEY (watch_history_integration_id) REFERENCES public.watch_history_integrations(id) ON DELETE CASCADE;


--
-- The settings the PHP settings migrations (database/settings) wrote: each one's default.
-- Appended to the dump, which holds no other table data but the migrations.
--

INSERT INTO public.settings ("group", name, locked, payload, created_at, updated_at)
SELECT "group", name, locked, payload::json, now(), now() FROM (VALUES
    ('general', 'admin_nav_active_preset', false, '"default"'),
    ('general', 'admin_nav_layout', false, 'null'),
    ('general', 'aiostreams_max_failover_candidates', false, '3'),
    ('general', 'aiostreams_rate_limit', false, '20'),
    ('general', 'alerts_on_import_failed', false, 'false'),
    ('general', 'alerts_on_job_failed', false, 'false'),
    ('general', 'alerts_on_subscription_expiring', false, 'false'),
    ('general', 'alerts_on_sync_invalidated', false, 'false'),
    ('general', 'allowed_urls', false, '[]'),
    ('general', 'app_output_enabled', false, 'true'),
    ('general', 'auto_backup_database', false, 'false'),
    ('general', 'auto_backup_database_delete_after_days', false, '0'),
    ('general', 'auto_backup_database_max_backups', false, '5'),
    ('general', 'auto_backup_database_schedule', false, '"0 3 * * *"'),
    ('general', 'broadcast_max_concurrent', false, '10'),
    ('general', 'cache_retention_mode', false, '"automatic"'),
    ('general', 'content_width', false, '"screen-2xl"'),
    ('general', 'copilot_api_key', false, 'null'),
    ('general', 'copilot_enabled', false, 'false'),
    ('general', 'copilot_global_tools', false, 'null'),
    ('general', 'copilot_mgmt_enabled', false, 'false'),
    ('general', 'copilot_model', false, 'null'),
    ('general', 'copilot_provider', false, 'null'),
    ('general', 'copilot_quick_actions', false, 'null'),
    ('general', 'copilot_system_prompt', false, 'null'),
    ('general', 'copilot_url', false, 'null'),
    ('general', 'default_series_stream_file_setting_id', false, 'null'),
    ('general', 'default_share_cache_across_playlists', false, 'false'),
    ('general', 'default_stream_profile_id', false, 'null'),
    ('general', 'default_vod_stream_file_setting_id', false, 'null'),
    ('general', 'default_vod_stream_profile_id', false, 'null'),
    ('general', 'device_pairing_enabled', false, 'true'),
    ('general', 'discord_alerts_enabled', false, 'false'),
    ('general', 'discord_webhook_url', false, 'null'),
    ('general', 'email_alerts_enabled', false, 'false'),
    ('general', 'email_alerts_recipients', false, 'null'),
    ('general', 'enable_cache', false, 'false'),
    ('general', 'enable_failover_resolver', false, 'false'),
    ('general', 'enable_provider_request_delay', false, 'false'),
    ('general', 'enable_silence_detection', false, 'false'),
    ('general', 'episode_placeholder_url', false, 'null'),
    ('general', 'failed_retry_cooldown_minutes', false, '15'),
    ('general', 'failover_fail_conditions', false, '[]'),
    ('general', 'failover_fail_conditions_enabled', false, 'false'),
    ('general', 'failover_fail_conditions_timeout', false, '5'),
    ('general', 'failover_resolver_url', false, '""'),
    ('general', 'force_video_player_proxy', false, 'false'),
    ('general', 'image_backdrop_width', false, '1280'),
    ('general', 'image_optimization_enabled', false, 'true'),
    ('general', 'image_photo_width', false, '300'),
    ('general', 'image_poster_width', false, '600'),
    ('general', 'image_quality', false, 'null'),
    ('general', 'image_title_logo_width', false, '800'),
    ('general', 'invalidate_import', false, 'false'),
    ('general', 'invalidate_import_threshold', false, '100'),
    ('general', 'logo_cache_permanent', false, 'false'),
    ('general', 'logo_placeholder_url', false, 'null'),
    ('general', 'logo_repository_enabled', false, 'false'),
    ('general', 'm3u_proxy_public_url_auto_resolve', false, 'false'),
    ('general', 'managed_logo_assets', false, '[]'),
    ('general', 'max_concurrent_floating_players', false, 'null'),
    ('general', 'mediaflow_proxy_password', false, 'null'),
    ('general', 'mediaflow_proxy_playlist_user_agent', false, 'true'),
    ('general', 'mediaflow_proxy_port', false, 'null'),
    ('general', 'mediaflow_proxy_rewrite_stream_urls', false, 'false'),
    ('general', 'mediaflow_proxy_url', false, 'null'),
    ('general', 'mediaflow_proxy_user_agent', false, 'null'),
    ('general', 'navigation_position', false, '"left"'),
    ('general', 'output_wan_address', false, 'false'),
    ('general', 'privacy_mode', false, 'false'),
    ('general', 'provider_max_concurrent_requests', false, '2'),
    ('general', 'provider_request_delay_ms', false, '500'),
    ('general', 'proxy_normalization_encoder', false, '"cpu"'),
    ('general', 'proxy_normalize_live_output', false, 'null'),
    ('general', 'proxy_stop_oldest_on_limit', false, 'false'),
    ('general', 'proxy_track_watch_history', false, 'false'),
    ('general', 'proxy_watch_history_retention_days', false, '30'),
    ('general', 'push_relay_enabled', false, 'true'),
    ('general', 'show_api_docs', false, 'false'),
    ('general', 'show_breadcrumbs', false, 'true'),
    ('general', 'show_logs', false, 'false'),
    ('general', 'show_queue_indicator', false, 'true'),
    ('general', 'show_queue_manager', false, 'false'),
    ('general', 'silence_check_interval', false, '10'),
    ('general', 'silence_duration', false, '3'),
    ('general', 'silence_failover_threshold', false, '3'),
    ('general', 'silence_monitoring_grace_period', false, '15'),
    ('general', 'silence_threshold_db', false, '-50'),
    ('general', 'silent_close_retry_enabled', false, 'false'),
    ('general', 'silent_close_retry_window', false, '60'),
    ('general', 'slack_alerts_enabled', false, 'false'),
    ('general', 'slack_webhook_url', false, 'null'),
    ('general', 'smtp_encryption', false, 'null'),
    ('general', 'smtp_from_address', false, '"hello@example.com"'),
    ('general', 'smtp_host', false, '"smtp.mailtrap.io"'),
    ('general', 'smtp_password', false, '""'),
    ('general', 'smtp_port', false, '2525'),
    ('general', 'smtp_username', false, '""'),
    ('general', 'sports_espn_api_url', false, 'null'),
    ('general', 'sports_espn_enabled', false, 'false'),
    ('general', 'sports_league_ids', false, 'null'),
    ('general', 'sports_tsdb_api_key', false, 'null'),
    ('general', 'sports_tsdb_enabled', false, 'false'),
    ('general', 'stream_file_sync_clean_special_chars', false, 'true'),
    ('general', 'stream_file_sync_enabled', false, 'false'),
    ('general', 'stream_file_sync_filename_codec', false, 'false'),
    ('general', 'stream_file_sync_filename_metadata', false, '[]'),
    ('general', 'stream_file_sync_filename_resolution', false, 'false'),
    ('general', 'stream_file_sync_filename_tmdb_id', false, 'false'),
    ('general', 'stream_file_sync_filename_year', false, 'false'),
    ('general', 'stream_file_sync_generate_nfo', false, 'false'),
    ('general', 'stream_file_sync_include_category', false, 'false'),
    ('general', 'stream_file_sync_include_season', false, 'false'),
    ('general', 'stream_file_sync_include_series', false, 'false'),
    ('general', 'stream_file_sync_location', false, 'null'),
    ('general', 'stream_file_sync_name_filter_enabled', false, 'false'),
    ('general', 'stream_file_sync_name_filter_patterns', false, 'null'),
    ('general', 'stream_file_sync_path_structure', false, '[]'),
    ('general', 'stream_file_sync_remove_consecutive_chars', false, 'true'),
    ('general', 'stream_file_sync_replace_char', false, '"space"'),
    ('general', 'stream_file_sync_tmdb_id_format', false, '"square"'),
    ('general', 'subscription_expiry_warning_days', false, '7'),
    ('general', 'suppress_success_notifications', false, 'false'),
    ('general', 'telegram_alerts_enabled', false, 'false'),
    ('general', 'telegram_bot_token', false, 'null'),
    ('general', 'telegram_chat_id', false, 'null'),
    ('general', 'tmdb_api_key', false, 'null'),
    ('general', 'tmdb_auto_create_groups', false, 'false'),
    ('general', 'tmdb_auto_enrich_on_fetch', false, 'false'),
    ('general', 'tmdb_auto_lookup_all_new', false, '"enabled"'),
    ('general', 'tmdb_auto_lookup_on_import', false, 'false'),
    ('general', 'tmdb_confidence_threshold', false, '80'),
    ('general', 'tmdb_language', false, '"en-US"'),
    ('general', 'tmdb_min_vote_count', false, '25'),
    ('general', 'tmdb_rate_limit', false, '40'),
    ('general', 'tv_notification_channels', false, '[{"name":"general","label":"General"},{"name":"info","label":"Info"},{"name":"danger","label":"Danger"},{"name":"warning","label":"Warning"},{"name":"success","label":"Success"},{"name":"dvr","label":"DVR"},{"name":"requests","label":"Requests"}]'),
    ('general', 'url_override', false, '""'),
    ('general', 'url_override_include_logos', false, 'false'),
    ('general', 'vod_series_poster_placeholder_url', false, 'null'),
    ('general', 'vod_stream_file_sync_clean_special_chars', false, 'true'),
    ('general', 'vod_stream_file_sync_enabled', false, 'false'),
    ('general', 'vod_stream_file_sync_filename_codec', false, 'false'),
    ('general', 'vod_stream_file_sync_filename_metadata', false, '[]'),
    ('general', 'vod_stream_file_sync_filename_resolution', false, 'false'),
    ('general', 'vod_stream_file_sync_filename_tmdb_id', false, 'false'),
    ('general', 'vod_stream_file_sync_filename_year', false, 'false'),
    ('general', 'vod_stream_file_sync_generate_nfo', false, 'false'),
    ('general', 'vod_stream_file_sync_include_season', false, 'false'),
    ('general', 'vod_stream_file_sync_include_series', false, 'false'),
    ('general', 'vod_stream_file_sync_location', false, 'null'),
    ('general', 'vod_stream_file_sync_name_filter_enabled', false, 'false'),
    ('general', 'vod_stream_file_sync_name_filter_patterns', false, 'null'),
    ('general', 'vod_stream_file_sync_path_structure', false, '[]'),
    ('general', 'vod_stream_file_sync_remove_consecutive_chars', false, 'true'),
    ('general', 'vod_stream_file_sync_replace_char', false, '"space"'),
    ('general', 'vod_stream_file_sync_tmdb_id_format', false, '"square"'),
    ('general', 'xtream_api_details', false, 'null')
) AS defaults ("group", name, locked, payload)
ON CONFLICT ("group", name) DO NOTHING;


--
-- PostgreSQL database dump complete
--

\unrestrict eMWkuhAb5BfcwPrmMdU0IOMCRfcgIODncwoT4dNRgjVbnEl5mJW9u5SHyatRqud

--
-- PostgreSQL database dump
--

\restrict 9r5rSIttPo6l7THfNV1BeIAMQMezfjCWSQYetjnLsbNv3uN25OLvAjjB5GWr69D

-- Dumped from database version 18.6
-- Dumped by pg_dump version 18.6

SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Data for Name: migrations; Type: TABLE DATA; Schema: public; Owner: -
--

COPY public.migrations (id, migration, batch) FROM stdin;
1	0001_01_01_000000_create_users_table	1
2	0001_01_01_000001_create_cache_table	1
3	0001_01_01_000002_create_jobs_table	1
4	2019_12_22_015115_create_short_urls_table	1
5	2019_12_22_015214_create_short_url_visits_table	1
6	2020_02_11_224848_update_short_url_table_for_version_two_zero_zero	1
7	2020_02_12_008432_update_short_url_visits_table_for_version_two_zero_zero	1
8	2020_04_10_224546_update_short_url_table_for_version_three_zero_zero	1
9	2020_04_20_009283_update_short_url_table_add_option_to_forward_query_params	1
10	2022_12_14_083707_create_settings_table	1
11	2024_12_17_203030_create_admin_user	1
12	2024_12_18_233316_create_notifications_table	1
13	2024_12_19_034846_create_imports_table	1
14	2024_12_19_034847_create_exports_table	1
15	2024_12_19_034848_create_failed_import_rows_table	1
16	2024_12_19_154247_create_playlists_table	1
17	2024_12_19_154248_create_groups_table	1
18	2024_12_19_154249_create_channels_table	1
19	2025_01_06_161153_add_import_batch_no_to_channels	1
20	2025_01_19_220431_add_import_batch_no_to_groups	1
21	2025_01_21_164226_create_epgs_table	1
22	2025_01_21_164227_create_epg_channels_table	1
23	2025_01_21_170519_add_synced_column_to_epgs	1
24	2025_01_21_170900_add_import_batch_to_epg_channels	1
25	2025_01_21_171508_add_status_to_epg	1
26	2025_01_21_171725_add_errors_columnd_to_epg	1
27	2025_01_21_173519_add_uploads_column_to_epg	1
28	2025_01_21_174319_add_user_id_to_epg_channels	1
29	2025_01_21_224113_add_icon_to_epg_channels	1
30	2025_01_22_200353_create_epg_programmes_table	1
31	2025_01_22_200738_remove_programme_column_from_epg_channels	1
32	2025_01_23_204711_add_sync_time_to_playlists	1
33	2025_01_28_152132_create_merged_playlists_table	1
34	2025_01_28_152133_create_merged_playlist_playlist_table	1
35	2025_01_28_152137_create_custom_playlists_table	1
36	2025_01_28_152138_create_channel_custom_playlist_table	1
37	2025_01_28_225053_add_sync_time_to_epgs	1
38	2025_01_28_225829_add_index_to_epg_channels	1
39	2025_01_29_190403_add_epg_channel_id_column_to_channels	1
40	2025_02_01_151321_drop_epg_programmes_table	1
41	2025_02_01_153803_add_uuid_column_to_epgs	1
42	2025_02_06_161829_add_auto_sync_toggle_to_playlists	1
43	2025_02_06_161839_add_auto_sync_toggle_to_epgs	1
44	2025_02_09_165446_add_avatar_url_to_users	1
45	2025_02_09_195223_create_filament-jobs-monitor_table	1
46	2025_02_09_215228_add_progress_column_to_playlists	1
47	2025_02_09_215233_add_progress_column_to_playlists	1
48	2025_02_13_171533_add_processing_flag_to_playlists	1
49	2025_02_13_171537_add_processing_flag_to_epgs	1
50	2025_02_13_215803_create_jobs_table	1
51	2025_02_13_224233_add_sync_interval_to_playlists	1
52	2025_02_13_224236_add_sync_interval_to_epgs	1
53	2025_02_14_214426_add_playlist_import_prefs_column_to_playlists	1
54	2025_02_14_222330_add_groups_column_to_playlists	1
55	2025_02_15_150422_reset_playlist_interval_on_playlists	1
56	2025_02_15_150833_reset_playlist_interval_on_epgs	1
57	2025_02_16_181719_create_epg_maps_table	1
58	2025_02_16_184838_add_counts_to_epg_maps	1
59	2025_02_16_193535_add_override_column_to_epg_maps	1
60	2025_02_18_173424_add_enable_toggle_to_playlists	1
61	2025_02_18_185618_add_internal_group_name_to_groups	1
62	2025_02_19_152211_add_is_custom_column_to_groups	1
63	2025_02_21_155914_drop_queue_monitors_table	1
64	2025_02_21_205916_add_uploads_column_to_playlists	1
65	2025_02_26_200928_add_xtream_columns_to_playlists	1
66	2025_02_27_221823_add_user_agent_ssl_prefs_to_playlists	1
67	2025_02_27_221833_add_user_agent_ssl_prefs_to_epgs	1
68	2025_02_27_224518_add_default_user_agent_to_playlists_and_epgs	1
69	2025_03_04_140444_add_editable_attributes_to_channels	1
70	2025_03_04_145644_add_icon_preference_toggle_to_channels	1
71	2025_03_05_142409_add_recurring_toggle_to_epg_maps	1
72	2025_03_05_145318_add_playlist_id_column_to_epg_maps	1
73	2025_03_05_165633_add_mapped_at_column_to_epg_maps	1
74	2025_03_06_155450_add_custom_id_and_url_to_channels	1
75	2025_03_07_153936_add_sort_column_to_channels	1
76	2025_03_07_190744_add_auto_channel_output_option_to_playlists	1
77	2025_03_09_161832_add_xtream_status_to_playlists	1
78	2025_03_10_205435_add_extvlcopt_column_to_channels	1
79	2025_03_12_215809_create_personal_access_tokens_table	1
80	2025_03_12_220659_create_breezy_sessions_table	1
81	2025_03_18_132548_add_auto_sort_order_to_playlists	1
82	2025_03_19_161419_add_enable_proxy_to_playlists	1
83	2025_03_19_161433_add_enable_proxy_to_custom_playlists	1
84	2025_03_19_161447_add_enable_proxy_to_merged_playlists	1
85	2025_03_20_131924_add_hdhr_tuners_to_playlists	1
86	2025_03_20_174644_add_kodi_drop_column_to_channels	1
87	2025_03_20_230059_add_channel_id_selection_to_playlists	1
88	2025_03_25_204141_add_preferred_local_to_epg	1
89	2025_03_31_212827_create_playlist_auths_table	1
90	2025_03_31_221549_add_authable_pivot_table	1
91	2025_04_03_140401_add_dummy_epg_config_to_playlists	1
92	2025_04_15_212653_add_short_url_columns_to_playlists	1
93	2025_04_19_175837_create_tag_tables	1
95	2025_04_21_203422_create_post_processes_table	1
96	2025_04_21_203508_create_processables_table	1
97	2025_04_21_213721_crate_post_processing_logs_table	1
98	2025_04_24_205934_add_new_column_to_channels	1
99	2025_04_24_205937_add_new_column_to_groups	1
100	2025_04_24_212113_create_playlist_sync_statuses_table	1
101	2025_04_24_214454_add_stats_meta_to_playlist_sync_status	1
102	2025_04_26_124521_add_dummy_epg_category_to_playlists	1
103	2025_04_28_170814_create_playlist_sync_status_logs_table	1
104	2025_04_28_170938_remove_and_move_sync_status_to_log_entries	1
106	2025_05_03_172748_add_user_agent_to_custom_merged_playlists	1
107	2025_05_05_180136_add_catchup_to_channels	1
108	2025_05_07_202251_remove_batch_job_tables	1
109	2025_05_09_145446_alter_notifications_data_to_jsonb	1
110	2025_05_09_220958_update_epg_channel_title_column	1
113	2025_05_20_135723_convert_json_to_jsonb	1
114	2025_05_21_185308_create_categories_table	1
115	2025_05_21_185309_create_series_table	1
116	2025_05_21_185310_create_seasons_table	1
117	2025_05_21_185311_create_episodes_table	1
118	2025_05_21_185917_add_series_progress_to_playlists	1
119	2025_05_21_192755_add_source_series_id_to_series	1
120	2025_05_21_213847_update_date_time_column	1
121	2025_05_22_114818_add_sort_order_to_series	1
122	2025_05_22_201214_add_sync_location_to_series	1
123	2025_05_24_124551_add_playlist_source_groups_table	1
124	2025_05_25_135318_live_enabled_by_default	1
125	2025_05_27_205110_add_proxy_options_to_playlists	1
128	2025_05_30_131848_create_channel_failovers_table	1
129	2025_05_30_152649_add_available_streams_to_playlists	1
130	2025_06_01_020531_add_sort_order_to_groups_table	1
132	2025_06_09_133035_add_addtl_display_names_to_epg_channels	1
133	2025_06_10_212659_add_additional_attributes_to_channels	2
134	2025_06_10_215740_update_playlist_id_column_allow_null_on_channels	2
138	2025_06_10_220321_add_custom_playlist_id_column_to_channels	3
139	2025_06_11_150943_add_available_streams_to_custom_playlists	3
140	2025_06_11_190844_add_prefix_suffix_ignore_tags_to_epg_maps	3
141	2025_06_11_205559_update_channel_name_to_allow_null_on_channels	4
142	2025_06_12_165152_add_tvg_shift_to_channels	5
143	2025_06_12_200107_update_shift_column_on_channels	5
144	2025_06_13_135855_add_vod_column_on_channels	5
145	2025_06_17_135730_create_shared_streams_table	5
146	2025_06_17_222347_add_error_message_to_shared_streams_table	5
147	2025_06_23_164102_add_additional_count_columns_to_epg_maps	5
148	2025_06_23_205558_add_container_extension_column_to_channels	5
149	2025_06_24_145609_add_info_meta_column_to_episodes	5
150	2025_06_24_223917_add_source_id_column_to_channels	5
151	2025_06_27_191925_add_unique_constraint_to_authenticatables_table	5
152	2025_06_30_161208_update_source_id_column_on_channels	5
154	2025_06_24_222534_add_additional_vod_columns_to_channels	7
155	2025_07_14_153343_change_playlist_uuid_column_type	7
156	2025_07_15_130656_change_custom_merged_playlist_uuid_column_type	8
157	2025_07_16_070133_update_playlist_column_types	9
158	2025_07_16_161107_create_series_custom_playlist_table	10
159	2025_07_21_082745_add_backup_before_sync_column_to_playlists	11
161	2025_07_22_074848_add_indexes_to_channels	12
162	2025_07_25_082930_add_is_cached_column_to_epgs	13
164	2025_07_31_175630_add_schedules_direct_fields_to_epgs_table	14
166	2025_08_02_062327_add_sd_config_column_to_epgs	15
167	2025_08_03_172048_add_conditions_to_post_processes	16
169	2025_08_06_072847_add_cache_meta_column_to_epgs	18
171	2025_08_08_070415_add_sync_toggle_to_playlists	18
172	2025_08_12_154638_add_cache_progress_to_epg_table	18
174	2025_08_16_150208_add_server_timezone_to_playlists	18
177	2025_08_20_134822_add_new_sync_index_columns_to_channels	20
178	2025_08_21_100430_add_programme_count_to_epgs	20
179	2025_08_21_142446_add_logo_internal_to_channels	20
181	2025_08_22_210003_add_mfa_column_to_users	21
182	2025_09_01_150234_update_shared_stream_type	22
185	2025_09_02_200144_add_enable_toggle_column_to_episodes	23
186	2025_09_03_072145_add_include_series_toggle_for_m3u	23
189	2025_09_03_080022_add_series_metadata_autofetch_toggle	24
190	2025_09_04_064050_add_stream_file_fields_to_channels	25
192	2025_09_04_081310_add_last_metadata_fetch_column_to_channels	27
194	2025_09_17_093008_add_stream_file_sync_include_category	29
195	2025_09_17_102510_update_schedule_intervals_to_cron_values	30
197	2025_09_18_151019_add_sd_metadata_column_to_epgs	31
198	2025_09_22_081912_change_series_name_column	32
200	2025_09_22_110254_add_logo_proxy_toggle_to_playlists	33
201	2025_09_13_093721_create_playlist_aliases_table	34
202	2025_09_14_101901_add_short_urls_to_playlist_aliases	34
203	2025_09_17_070541_add_proxy_field_to_playlist_aliases	34
205	2025_09_17_102508_update_schedule_intervals_to_cron_values	34
206	2025_09_22_111113_add_logo_proxy_toggle_to_playlisy_aliases	34
207	2025_09_26_115419_add_custom_icon_to_epg_channels	34
211	2025_10_01_074107_add_sync_vod_files_to_playlists	36
212	2025_10_01_081952_add_enable_toggles_to_groups_and_categories	37
213	2025_09_30_094734_add_auto_merge_settings_to_playlists	38
214	2025_10_01_150410_update_m3u_channel_source_id	38
215	2025_10_02_083138_add_channels_column_to_epg_maps	38
216	2025_10_05_085522_add_metadata_to_series_seasons	39
218	2025_10_10_074714_add_missing_metadata_columns_to_channels	40
219	2025_10_11_000000_add_emby_settings	40
220	2025_10_11_000002_add_plot_cover_to_episodes	40
221	2025_10_11_140000_add_source_type_to_playlists	40
222	2025_10_16_000000_add_emby_groups_categories_settings	40
223	2025_10_16_111539_create_stream_profiles_table	40
225	2025_10_16_120000_add_stream_profile_to_playlists	40
226	2025_10_17_000000_add_emby_config_to_playlists	40
227	2025_10_22_084343_add_ custom_headers_to_playlists	40
228	2025_10_23_170508_add_vod_stream_profile_to_playlists	40
230	2025_10_26_111922_add_format_to_stream_profiles	40
231	2025_10_31_154628_drop_emby_integration_columns	40
232	2025_10_31_154759_drop_emby_integration_columns	40
233	2025_11_06_160248_add_include_vod_in_m3u_toggle_to_playlists	40
234	2025_11_06_231420_add_processing_tracking_to_epgs_table	40
235	2025_11_13_144146_add_strict_ts_mode_flag_to_playlists	40
236	2025_11_16_000001_update_default_profiles_to_cbr	40
238	2025_12_01_144108_add_batch_no_to_categories	42
239	2025_12_01_152218_create_source_categories_table	42
241	2025_12_08_230327_add_vod_sync_status_to_playlist	44
242	2025_12_08_230346_add_type_to_groups	44
245	2025_12_08_231053_update_playlist_processing_column	45
246	2025_12_09_151708_update_default_group_type	46
247	2025_12_09_172010_add_vod_groups_from_live	47
256	2025_12_10_162617_add_preprocssing_options_to_playlists	48
258	2025_12_13_000000_create_media_server_integrations_table	50
265	2025_12_16_213335_add_source_group_id_to_source_groups	54
266	2024_12_16_000001_create_strm_file_mappings_table	55
267	2025_06_18_100000_add_tmdb_fields_to_channels_and_series	56
269	2025_12_15_000001_change_source_ids_to_bigint	57
270	2025_12_17_000001_create_playlist_profiles_table	57
271	2025_12_17_000002_add_profiles_enabled_to_playlists	57
276	2025_12_21_211656_update_cover_field_on_series	58
277	2024_12_27_000001_add_sync_fields_to_media_server_integrations	59
278	2026_01_01_180012_add_available_streams_column_to_merged_playlists	60
279	2025_12_14_000001_add_sync_fields_to_media_server_integrations	61
280	2026_01_03_181027_add_url_to_playlist_profiles_table	61
282	2026_01_06_072918_add_nfo_hash_to_strm_file_mappings	63
283	2026_01_09_000001_add_expires_at_to_playlist_auths_table	64
284	2026_01_09_000002_add_expires_at_to_playlist_aliases_table	64
285	2026_01_11_000001_add_xtream_api_message_to_general_settings	64
287	2026_01_12_000001_create_networks_table	64
288	2026_01_12_000002_add_broadcast_settings_to_networks_table	64
289	2026_01_12_000002_create_network_content_table	64
290	2026_01_12_000003_create_network_programmes_table	64
291	2026_01_12_000004_add_uuid_to_networks_table	64
293	2026_01_12_150000_add_include_networks_toggle_for_m3u	64
294	2026_01_12_160000_add_network_id_to_channels	64
295	2026_01_13_000001_add_network_playlist_support	64
296	2026_01_14_091205_add_progress_and_status_to_media_server_integrations	64
297	2026_01_14_213500_add_broadcast_reference_to_networks_table	64
298	2026_01_14_214227_ensure_broadcast_reference_columns_present	64
299	2026_01_14_214257_add_broadcast_initial_offset_seconds_to_networks_table	64
300	2026_01_15_000001_add_broadcast_requested_to_networks_table	64
301	2026_01_19_122403_add_scheduled_start_to_networks_table	64
302	2026_01_19_124939_add_broadcast_error_to_networks_table	64
303	2026_01_20_000001_add_schedule_window_days_to_networks_table	64
304	2026_01_21_075635_add_xtream_status_to_playlist_alias	64
305	2026_01_22_000001_add_hls_sequence_tracking_to_networks_table	64
306	2026_01_22_000002_add_transcode_mode_to_networks_table	64
307	2026_01_24_000001_add_transcode_fields_to_networks_table	64
308	2026_01_25_000001_add_enable_series_toggle_to_playlists	64
309	2026_01_26_071539_add_sd_debug_to_epgs	64
310	2026_01_26_085249_add_epg_map_bypass_to_channels	64
311	2026_01_27_081505_add_can_merge_to_channels	64
313	2026_01_27_100000_create_stream_file_settings_table	65
314	2026_01_27_100001_add_stream_file_setting_id_to_tables	65
315	2026_01_27_100002_migrate_stream_file_settings_data	65
316	2026_01_31_000001_change_episode_unique_index	66
317	2026_01_31_000000_add_library_selection_to_media_server_integrations	67
319	2026_02_04_071621_add_sort_column_to_categories	68
320	2026_01_31_103436_add_media_server_refresh_to_stream_file_settings_table	69
321	2026_02_06_000001_add_local_media_fields_to_media_server_integrations	69
322	2026_02_07_000001_make_media_server_host_api_nullable	69
323	2026_02_07_211333_add_auto_fetch_metadata_to_media_server_integrations	69
324	2026_02_08_153537_add_tmdb_id_to_episodes_table	69
325	2026_02_11_000001_add_use_sticky_session_to_playlists	69
326	2026_02_11_161020_add_permissions_to_users_table	69
328	2026_02_16_070245_add_missing_id_channel_by_type_to_channels	69
329	2026_02_16_120000_add_is_merged_to_epgs_table	69
330	2026_02_16_120001_create_merged_epg_epg_table	69
331	2026_02_16_140000_create_assets_table	69
333	2026_02_16_170000_add_sort_order_to_merged_epg_epg_table	69
334	2026_02_17_110000_add_tmdb_id_apply_to_to_stream_file_settings_table	69
335	2026_02_19_000000_add_auto_retry_503_to_playlists_table	69
337	2026_03_02_100000_add_folder_metadata_to_stream_file_settings_table	69
338	2026_03_04_000001_add_auto_sync_series_stream_files_to_playlists	69
339	2026_03_04_000001_create_playlist_viewers_table	70
340	2026_03_04_000002_create_viewer_watch_progress_table	70
341	2026_03_04_000003_seed_admin_playlist_viewers	70
342	2026_03_04_000004_add_playlist_auth_id_to_playlist_viewers	71
343	2026_02_27_000001_add_channel_number_to_channel_custom_playlist_table	72
344	2026_02_28_175430_add_webdav_credentials_to_media_server_integrations	73
345	2026_03_02_032037_deduplicate_series_and_add_unique_index	73
346	2026_03_04_000001_add_group_name_to_networks_table	73
347	2026_03_05_044254_add_manual_schedule_recurrence_to_networks_table	73
348	2026_03_05_170000_add_schedule_gap_seconds_to_networks_table	73
349	2026_03_05_220000_add_sort_order_and_pinned_start_time_to_network_programmes_table	73
350	2026_03_06_000001_add_broadcast_retry_tracking_to_networks_table	73
351	2026_03_06_000002_add_broadcast_transcode_session_id_to_networks_table	73
352	2025_12_09_100000_add_soft_deletes_to_groups_table	74
355	2026_03_11_000001_add_bypass_provider_limits_to_playlists_table	74
356	2026_03_11_183021_add_broadcast_boot_recovery_until_to_networks_table	74
357	2026_03_15_000001_add_enable_provider_affinity_to_playlists_table	74
358	2026_03_15_000002_add_find_replace_rules_to_playlists_table	74
359	2026_03_15_160500_add_on_demand_broadcast_fields_to_networks_table	74
360	2026_03_18_000001_create_extension_plugins_table	74
361	2026_03_18_000002_create_extension_plugin_runs_table	74
362	2026_03_18_000003_create_extension_plugin_run_logs_table	74
363	2026_03_18_000004_add_lifecycle_fields_to_extension_plugin_runs_table	74
364	2026_03_18_083841_drop_enabled_from_alias	74
365	2026_03_19_000001_add_installation_lifecycle_to_extension_plugins_table	74
366	2026_03_19_000003_add_security_controls_to_extension_plugins_table	74
367	2026_03_19_000004_create_plugin_install_reviews_table	74
368	2026_03_20_000001_add_must_change_password_to_users_table	74
369	2026_03_20_000005_add_source_metadata_to_plugin_install_reviews_table	74
370	2026_03_23_000001_add_timezone_and_date_format_to_general_settings	74
371	2026_03_23_234516_add_disable_catchup_to_playlists_table	74
372	2026_03_24_150115_add_sort_alpha_config_to_playlists_table	74
373	2026_03_24_175645_add_enable_new_vod_to_playlists	74
374	2026_03_24_184303_create_channel_scrubbers_table	74
375	2026_03_24_184304_create_channel_scrubber_logs_table	74
376	2026_03_24_184305_create_channel_scrubber_log_channels_table	74
377	2026_03_24_222722_add_performance_indexes	74
378	2026_03_24_232344_add_url_type_to_stream_file_settings_table	74
379	2026_03_27_211617_add_oidc_id_to_users_table	74
380	2026_03_27_223323_add_is_admin_to_users_table	74
381	2026_03_28_160729_add_plex_management_fields_to_media_server_integrations	74
382	2026_03_29_000001_add_xtream_fallback_urls_to_playlists_table	74
383	2026_03_29_113111_add_plex_dvr_device_and_playlist_fields_to_media_server_integrations	74
384	2026_03_29_130008_replace_plex_dvr_columns_with_tuners_json	74
385	2026_03_31_080019_add_auto_probe_streams_to_playlists_table	74
386	2026_03_31_092743_add_stream_stats_to_channels_table	74
387	2026_03_31_155918_add_probe_enabled_to_channels_table	74
388	2026_03_31_174421_add_locale_to_users_table	74
390	2026_04_03_174332_create_copilot_conversations_table	74
391	2026_04_03_174333_create_copilot_messages_table	74
392	2026_04_03_174334_create_copilot_tool_calls_table	74
393	2026_04_03_174335_create_copilot_audit_logs_table	74
394	2026_04_03_174336_create_copilot_rate_limits_table	74
395	2026_04_03_174337_create_copilot_token_usages_table	74
396	2026_04_03_174338_create_copilot_agent_memories_table	74
397	2026_04_06_122735_add_uuid_to_channels	74
399	2026_04_08_095437_add_update_check_columns_to_extension_plugins_table	74
404	2026_04_10_214646_add_proxy_settings_to_channels_table	76
406	2026_04_13_175306_add_group_filter_to_playlist_aliases_table	78
407	2026_04_13_214736_add_backend_to_stream_profiles	79
408	2026_04_14_013133_add_cookies_to_stream_profiles	80
414	2026_04_16_174410_add_use_batching_to_channel_scrubbers	81
415	2026_04_16_214902_add_last_modified_to_series	82
417	2026_04_06_000001_create_dvr_settings_table	83
418	2026_04_06_000002_create_dvr_recording_rules_table	83
419	2026_04_06_000003_create_dvr_recordings_table	83
420	2026_04_06_000005_create_epg_programmes_table	83
421	2026_04_11_164905_add_temp_paths_to_dvr_recordings_table	83
422	2026_04_11_191052_add_dvr_recording_id_to_channels_and_episodes_tables	83
423	2026_04_17_002155_add_probe_settings_to_playlists_table	83
424	2026_04_20_185129_add_sort_to_channel_custom_playlist_table	83
425	2026_04_20_222636_add_auto_sync_to_custom_config_to_playlists_table	83
426	2026_04_20_233357_add_unique_constraint_to_custom_playlist_pivot_tables	83
427	2026_04_21_123625_add_post_processing_step_to_dvr_recordings	83
428	2026_04_21_163154_add_use_proxy_to_dvr_settings_table	83
429	2026_04_22_074123_add_proxy_network_id_to_dvr_recordings	83
430	2026_04_22_075146_add_dvr_profile_to_dvr_settings	83
431	2026_04_22_085605_make_storage_path_nullable_in_dvr_settings	83
432	2026_04_23_102005_drop_ffmpeg_path_from_dvr_settings	83
433	2026_04_23_110000_add_previously_shown_and_premiere_to_epg_programmes_table	83
434	2026_04_27_194233_add_dvr_fields_to_playlist_auths_table	83
435	2026_04_27_194244_add_playlist_auth_id_to_dvr_recordings_table	83
436	2026_04_27_195037_add_playlist_auth_id_to_dvr_recording_rules_table	83
437	2026_04_30_075443_rename_cookies_to_cookies_path_in_stream_profiles	83
438	2026_04_30_092713_add_trash_guide_fields_to_channels_table	83
439	2026_04_30_092714_add_trash_guide_fields_to_stream_file_settings_table	83
440	2026_04_30_092715_update_episodes_for_trash_guide_naming	83
441	2026_04_30_195054_add_series_key_to_dvr_recordings_and_rules	83
442	2026_04_30_231113_add_series_mode_to_dvr_recording_rules	83
443	2026_04_30_231322_add_stream_profile_id_to_groups_table	83
444	2026_04_30_233614_add_user_cancelled_and_attempt_count_to_dvr_recordings	83
445	2026_05_01_000000_add_rule_columns_to_stream_profiles_table	83
446	2026_05_01_060008_add_auto_probe_vod_streams_to_playlists_table	83
447	2026_05_01_084438_add_match_mode_and_tmdb_id_to_dvr_recording_rules	83
448	2026_05_01_085539_add_tmdb_id_to_epg_programmes	83
449	2026_05_01_091537_add_programme_uid_to_dvr_recordings	83
450	2026_05_01_222716_drop_storage_path_from_dvr_settings	83
451	2026_05_03_085917_add_generate_nfo_files_to_dvr_settings_table	83
452	2026_05_05_110620_enable_probe_by_default_on_episodes	83
453	2026_05_06_064534_convert_stream_stats_to_jsonb_in_channels_table	83
454	2026_05_09_110326_add_source_channel_id_to_dvr_recording_rules_table	83
456	2026_05_12_000001_add_comskip_to_dvr_settings_table	83
457	2026_05_12_000002_add_enable_comskip_to_dvr_recording_rules_table	83
458	2026_05_15_143803_create_sync_runs_table	83
459	2026_05_19_000000_add_include_disabled_channels_to_dvr_settings_table	83
460	2026_05_19_033515_add_series_defaults_to_dvr_settings_table	83
461	2026_05_19_105058_add_dvr_recording_to_viewer_watch_progress_content_type	83
462	2026_05_20_111840_change_sort_to_decimal_in_channel_custom_playlist_table	83
463	2026_05_20_154034_add_disable_m3u_xtream_format_to_playlists_table	83
464	2026_05_20_161115_add_disable_m3u_xtream_format_to_custom_playlists_table	83
465	2026_05_20_161115_add_disable_m3u_xtream_format_to_merged_playlists_table	83
466	2026_05_21_095110_add_max_connections_to_playlist_auths_table	83
468	2026_05_22_095313_add_remote_webdav_fields_to_media_server_integrations	83
469	2026_05_22_160829_add_use_torrent_parser_to_media_server_integrations	83
471	2026_05_28_122925_add_processing_config_to_custom_playlists_table	83
472	2026_06_02_074756_add_max_connections_to_stream_profiles	83
473	2026_06_05_144458_add_group_and_series_invalidation_thresholds_to_general_settings	83
474	2026_06_07_000000_add_auto_probe_scope_settings_to_playlists_table	83
475	2026_06_07_000000_create_episode_failovers_table	83
476	2026_06_07_000001_create_queue_monitor_table	83
478	2026_06_09_152253_add_performance_indexes_to_channels_table	83
479	2026_06_10_112110_add_sort_to_series_custom_playlist_table	83
480	2026_06_10_142818_add_source_id_to_epg_channels	83
481	2026_06_16_081541_add_auto_sort_groups_to_playlists	83
482	2026_06_16_181252_create_arr_integrations_table	83
483	2026_06_17_080057_add_tvg_type_field_to_channels	83
484	2026_06_17_080524_add_tvg_type_outout_to_playlists	83
485	2026_06_17_234855_add_webhook_secret_to_arr_integrations_table	83
486	2026_06_17_234856_create_arr_queue_events_table	83
487	2026_06_18_143851_create_playlist_request_settings_and_migrate_arr_integrations	83
488	2026_06_20_000001_add_protect_failover_channels_to_channel_scrubbers	84
489	2026_06_20_000002_add_last_scrubber_state_to_channels_table	84
490	2026_06_20_000003_add_rebuild_failovers_after_scan_to_channel_scrubbers	84
491	2026_06_24_090157_add_episode_number_to_viewer_watch_progress_table	85
496	2026_06_24_172548_add_auto_approve_requests_to_playlist_auths_table	86
497	2026_06_24_172549_create_media_requests_table	86
498	2026_06_26_162745_add_auto_resync_columns_to_epgs_table	87
502	2026_06_29_131800_create_aed_profiles_table	88
503	2026_06_29_131900_add_aed_profile_id_to_channels_and_groups	88
504	2026_06_29_132000_add_dummy_epg_fallback_order_to_playlists	88
506	2026_06_29_133504_add_override_to_aed_profiles	89
508	2026_06_30_091051_create_tv_notifications_table	90
509	2026_06_26_000001_add_request_enabled_to_playlist_auths_table	91
520	2026_07_02_082418_add_source_group_id_to_groups_table	93
521	2026_07_07_082909_make_pre_post_event_format_nullable_on_aed_profiles	94
522	2026_07_07_101917_add_aiostreams_fields_to_media_server_integrations	95
523	2026_07_07_132141_add_aiostreams_enabled_to_playlist_auths_table	96
524	2026_07_07_132141_add_aiostreams_integration_id_to_playlists_table	96
525	2026_07_07_133649_backfill_aiostreams_playlist_source_type	97
526	2026_07_07_134234_add_aiostreams_integration_id_to_playlist_auths_table	97
527	2026_07_07_135511_add_aiostreams_logo_to_media_server_integrations_table	98
529	2026_07_07_144722_add_aiostreams_selected_catalog_ids_to_media_server_integrations_table	99
530	2026_07_07_164748_backfill_morph_map_aliases_in_taggables	100
532	2026_07_08_065620_backfill_morph_map_aliases_in_authenticatables	102
533	2026_07_08_065620_backfill_morph_map_aliases_in_playlist_viewers	102
534	2026_07_08_113053_add_aio_progress_to_viewer_watch_progress_table	103
535	2026_07_08_121559_add_episode_title_to_viewer_watch_progress_table	104
540	2026_07_12_091756_create_epg_map_candidates_table	105
541	2026_07_12_124523_add_candidates_building_to_epg_maps_table	105
542	2026_07_12_142121_add_candidates_progress_to_epg_maps_table	106
543	2025_04_21_140953_create_general_settings	107
544	2025_05_01_160604_add_mfp_user_agent_fields	107
545	2025_05_16_070340_add_ffmpeg_codec_fields	107
546	2025_05_19_130544_add_ffmpeg_path_select_option	107
547	2025_05_29_152250_add_hw_accell_ffmpeg_settings	107
548	2025_05_29_180906_add_ffmpeg_custom_command_template_settings	107
549	2025_06_03_190045_add_ffmpeg_hls_settings	107
550	2025_06_11_000000_add_mediaflow_rewrite_stream_urls	107
551	2025_07_22_000000_add_ffprobe_path_select_option	107
552	2025_08_03_181426_add_smtp_settings_fields	107
553	2025_08_07_140326_add_stream_file_sync_options	107
554	2025_08_16_110411_add_video_player_proxy_options	107
555	2025_08_20_100536_add_sync_abort_options	107
556	2025_09_04_064323_add_vod_sync_location_settings	107
557	2025_09_05_082037_add_backup_schedule_to_settings	107
558	2025_09_17_093017_add_stream_file_sync_include_category	107
559	2025_09_30_160741_add_wan_output_toggle	107
560	2025_10_09_074924_add_additional_stream_file_options	107
561	2025_10_16_113626_add_stream_profile_to_proxy	107
562	2025_10_23_170528_add_vod_stream_profile_to_proxy	107
563	2025_11_30_000000_add_m3u_proxy_public_url_auto_resolve	107
564	2025_12_06_204505_migration_add_proxy_failover_resolver_settings	107
565	2025_12_10_215851_add_proxy_override_variables_to_settings	107
566	2025_12_14_000000_add_provider_request_delay_settings	107
567	2025_12_15_000000_add_name_filter_options_to_stream_sync	107
568	2025_12_16_000000_add_proxy_stop_oldest_stream_setting	107
569	2025_12_18_000000_add_tmdb_integration_settings	107
570	2025_12_31_000000_add_nfo_generation_settings	107
571	2026_01_12_000001_add_broadcast_settings	107
572	2026_01_12_075221_add_xtream_api_details	107
573	2026_01_27_100000_add_stream_file_setting_ids	107
574	2026_02_16_000000_add_logo_asset_settings	107
575	2026_02_16_150000_add_logo_repository_enabled_setting	107
576	2026_02_19_000000_add_failover_fail_conditions_settings	107
577	2026_03_09_130601_add_allowed_urls	107
578	2026_03_11_000000_add_silence_detection_settings	107
579	2026_04_03_000000_add_copilot_settings	107
580	2026_04_06_195321_add_copliot_url	107
581	2026_04_07_000000_add_max_concurrent_floating_players	107
582	2026_04_12_000000_add_tmdb_auto_create_groups_setting	107
583	2026_05_11_000000_add_alert_settings	107
584	2026_05_22_000000_add_suppress_success_notifications_setting	107
585	2026_05_26_000000_add_tmdb_auto_lookup_all_new_setting	107
586	2026_06_09_000000_add_show_queue_indicator_setting	107
587	2026_06_30_000000_add_tv_notification_channels_setting	107
588	2026_06_30_000001_seed_default_tv_notification_channels	107
589	2026_06_30_104923_add_pin_fields_to_network_content_table	107
590	2026_07_02_103505_add_chain_id_to_network_content_table	107
591	2026_07_04_000001_add_track_preferences_to_networks_table	107
592	2026_07_11_185834_add_channel_enable_rules_to_playlists_table	107
593	2026_07_12_000000_add_telegram_alert_settings	107
594	2026_07_13_000001_add_proxy_access_to_playlist_auths_table	107
595	2026_07_15_075138_add_inherit_dns_failover_to_playlist_aliases_table	107
596	2026_07_16_000000_add_track_preferences_to_network_content_table	107
597	2026_07_16_174950_add_active_request_unique_index_to_media_requests_table	107
598	2026_07_20_133625_make_dvr_settings_owner_polymorphic	107
599	2026_07_20_133625_make_playlist_request_settings_owner_polymorphic	107
600	2026_07_20_133626_add_aiostreams_integration_id_to_custom_and_merged_playlists_table	107
601	2026_07_20_150757_backfill_and_drop_aiostreams_integration_id_from_playlist_auths	107
602	2026_07_21_094928_add_group_ids_to_epg_maps_table	107
603	2026_07_23_000000_add_push_relay_settings	107
604	2026_07_23_101157_create_push_device_tokens_table	107
605	2026_07_24_070035_widen_epg_channels_text_columns	107
606	2026_07_24_105218_add_app_output_toggle_for_xapi	107
607	2026_07_25_080346_add_playlist_auth_id_to_tv_notifications_and_push_device_tokens_table	107
608	2026_07_25_083202_append_dvr_and_requests_notification_channels	107
609	2026_07_25_214750_create_tv_notification_reads_table	107
610	2026_07_27_081937_create_viewer_favorites_table	107
611	2026_07_27_085749_add_cross_reference_and_aio_metadata_to_viewer_favorites_table	107
612	2026_07_30_120000_normalize_dvr_datetime_columns_to_utc	107
613	2026_07_31_161210_add_aiostreams_fields_to_channels_table	107
614	2026_07_31_161211_add_is_custom_and_aiostreams_fields_to_series_seasons_episodes	107
615	2026_07_31_161212_add_aiostreams_resolution_settings	107
616	2026_08_02_124332_create_emby_library_mappings_table	107
617	2026_08_02_221647_add_emby_publisher_writable_paths_to_media_server_integrations_table	107
618	2026_08_02_225754_add_library_publishing_enabled_to_playlist_auths_table	107
619	2026_08_04_120000_remove_discardcorrupt_igndts_from_default_profiles	107
620	2026_08_05_073734_create_table_column_preferences_table	107
621	2026_08_06_102658_create_device_authorizations_table	107
622	2026_08_06_120000_add_device_pairing_enabled_setting	107
623	2026_08_07_000000_add_natural_sort_key_function	107
624	2026_08_13_132554_add_content_type_toggles_to_merged_playlist_playlist_table	107
625	2026_08_13_152317_add_url_find_replace_rules_to_playlists_table	107
626	2026_08_14_112349_add_force_channel_numbering_to_playlists_tables	107
627	2026_08_14_120000_drop_server_timezone_from_non_standard_playlists	107
628	2026_08_19_230000_add_tmdb_min_vote_count_setting	107
629	2026_08_21_000000_add_backup_delete_after_days_to_settings	107
630	2026_08_21_193705_add_emby_managed_setup_to_media_server_integrations_table	107
631	2026_08_27_120000_create_tv_devices_table	107
632	2026_08_27_120100_add_device_identity_to_push_device_tokens_table	107
633	2026_08_28_102952_add_merged_playlist_id_to_playlist_aliases_table	107
634	2026_08_28_150000_add_merged_group_support_to_groups_and_categories	107
635	2026_08_30_112845_add_sd_login_cooldown_until_to_epgs_table	107
636	2026_08_30_130007_create_dynamic_groups_table	107
637	2026_08_30_130008_create_dynamic_group_items_table	107
638	2026_08_30_130009_add_dynamic_groups_config_to_playlists_table	107
639	2026_08_31_090714_add_playlist_id_and_optimize_import_to_epgs_table	107
640	2026_08_31_120000_add_tmdb_id_index_to_channels_and_series	107
641	2026_09_02_155634_add_reclassify_groups_to_tmdb_genres_to_playlists_table	107
642	2026_09_03_100000_create_bouquets_table	107
643	2026_09_03_100001_create_bouquet_playlist_alias_table	107
644	2026_09_03_120000_split_reclassify_toggle_into_vod_and_series_in_playlists_table	107
645	2026_09_04_120000_cleanup_series_with_no_source_series_id	107
646	2026_09_04_130000_add_aiostreams_meta_id_prefixes_to_media_server_integrations_table	107
647	2026_09_04_131806_create_dynamic_group_item_snapshots_table	107
648	2026_09_04_151353_add_dummy_epg_days_to_playlists_table	107
649	2026_09_04_151354_add_dummy_epg_days_to_aed_profiles_table	107
650	2026_09_04_160000_add_dummy_epg_days_to_custom_and_merged_playlists_table	107
651	2026_09_05_164755_add_merged_playlist_id_to_bouquets_table	107
652	2026_09_07_000000_add_aiostreams_tmdb_enrich_to_media_server_integrations_table	107
653	2026_09_08_000000_add_transcode_recordings_to_dvr_settings_table	107
654	2026_09_08_120000_create_cached_content_files_table	107
655	2026_09_09_000000_create_provider_migration_plan_rows_table	107
656	2026_09_10_000000_add_sports_dedup_days_to_dvr_settings_table	107
657	2026_09_10_000001_add_sports_dedup_days_to_dvr_recording_rules_table	107
658	2026_09_10_120036_add_admin_navigation_settings	107
659	2026_09_16_094222_add_output_toggles_to_playlists	107
660	2026_09_16_130000_add_cache_columns_to_playlists_table	107
661	2026_09_16_140000_add_cache_settings	107
662	2026_09_21_000000_add_tmdb_auto_enrich_on_fetch_setting	107
663	2026_09_23_095607_add_tmdb_id_to_viewer_watch_progress_table	107
664	2026_09_24_000000_add_custom_playlist_names_to_provider_migration_plan_rows_table	107
665	2026_09_24_102138_add_library_create_requested_at_to_emby_library_mappings_table	107
666	2026_09_25_120000_add_cache_time_to_epgs_table	107
667	2026_09_27_120000_widen_director_and_genre_on_series	107
668	2026_09_28_120000_add_sd_lineup_ids_to_epgs_table	107
669	2026_09_29_000000_add_position_to_dynamic_group_items_table	107
670	2026_09_29_120000_add_sort_by_channel_number_to_playlists_tables	107
671	2026_09_30_000000_add_auto_resync_columns_to_playlists_table	107
672	2026_09_30_000000_add_failed_retry_cooldown_minutes_setting	107
673	2026_09_30_000001_create_agent_conversations_table	107
674	2026_09_30_000002_add_rating_to_copilot_messages_table	107
675	2026_09_30_000003_add_provider_id_to_copilot_tool_calls_table	107
676	2026_10_01_000000_add_image_optimization_settings	107
677	2026_10_01_100000_add_alerts_on_sync_invalidated_setting	107
678	2026_10_01_120000_create_tv_device_logs_table	107
679	2026_10_01_145737_add_prefer_media_server_sources_to_playlists_table	107
680	2026_10_01_145738_create_media_source_matches_table	107
681	2026_10_02_234202_add_managed_by_to_cached_content_files_table	107
682	2026_10_02_234203_create_cached_content_file_dynamic_groups_table	107
683	2026_10_04_000000_add_probe_failure_and_scope_settings	107
684	2026_10_05_120000_add_cache_enabled_to_arr_integrations_table	107
685	2026_10_05_235149_create_arr_cache_movies_table	107
686	2026_10_06_152330_detach_mismatched_alias_bouquets	107
687	2026_10_07_120000_add_default_auth_to_playlist_tables	107
688	2026_10_08_001758_add_arr_failback_to_cached_content_files	107
689	2026_10_08_120000_add_content_type_to_playlist_sync_status_logs	107
690	2026_10_08_150000_add_auto_include_patterns_to_bouquets_table	107
691	2026_10_11_120000_add_channel_minor_to_channels_tables	107
692	2026_10_12_090000_add_only_unmatched_to_merged_playlist_playlist_table	107
693	2026_10_14_120000_add_source_added_at_to_channels	107
694	2026_10_14_130000_project_network_channels_for_network_playlists	107
695	2026_10_15_000000_add_privacy_mode_setting	107
696	2026_10_15_015413_make_dvr_rule_padding_signed	107
697	2026_10_17_000000_add_silent_close_retry_settings	107
698	2026_10_20_120000_add_sd_auth_block_to_epgs_table	107
699	2026_10_21_082626_add_sd_cooldown_reason_to_epgs_table	107
700	2026_10_21_120000_add_proxy_options_to_channels	107
701	2026_10_22_000000_add_proxy_live_normalization_settings	107
702	2026_10_23_100434_add_is_default_cache_target_to_arr_integrations_table	107
703	2026_10_23_110235_add_auto_synced_playlist_id_to_custom_playlist_pivots	107
704	2026_10_25_231748_widen_channels_source_id_unique_index_with_is_vod	107
705	2026_10_26_224334_add_kind_to_bouquets_table	107
706	2026_10_27_083233_backfill_name_internal_on_custom_groups	107
707	2026_10_28_081405_add_auto_sort_categories_to_playlists	107
708	2026_11_03_000000_add_sports_espn_settings	107
709	2026_11_03_110649_add_sports_matching_to_aed_profiles	107
710	2026_11_03_112131_create_viewer_sports_follows_table	107
711	2026_11_04_000000_add_sports_tsdb_settings	107
712	2026_11_04_000001_add_sports_league_scope_setting	107
713	2026_11_04_074946_add_file_missing_since_to_dvr_recordings_table	107
714	2026_11_08_073909_backfill_auto_sort_groups_for_m3u_playlists	107
715	2026_11_08_112417_add_playlist_auth_ids_to_device_authorizations_table	107
716	2026_11_09_093927_add_user_login_to_media_server_integrations_table	107
717	2026_11_09_111832_create_watch_history_integrations_table	107
718	2026_11_09_131501_create_stream_watch_sessions_table	107
719	2026_11_09_150637_create_tv_client_profiles_table	107
720	2026_11_09_150638_add_tv_client_profile_id_to_playlist_auths_table	107
721	2026_11_09_162250_create_tv_home_screens_table	107
722	2026_11_10_000000_add_proxy_watch_history_settings	107
723	2026_11_12_155143_add_api_endpoints_to_extension_plugins_table	107
724	2026_11_15_000000_add_email_alert_settings	107
725	2026_11_15_000000_add_subscription_expiry_alert_settings	107
726	2026_11_17_165950_create_aio_streams_match_profiles_table	107
727	2026_11_17_165951_add_aio_match_profile_columns	107
728	2026_11_18_120547_create_series_failovers_table	107
729	2026_11_19_072003_add_preserve_local_metadata_to_playlists_table	107
730	2026_11_20_082601_add_catchup_channel_id_to_channels_table	107
731	2026_11_25_090000_add_m3u_url_template_to_playlist_aliases_table	107
732	2026_11_26_082330_restore_partial_media_requests_active_unique_index	107
733	2026_11_26_090000_add_profiles_redirect_columns_to_playlists_table	107
734	2026_11_26_120000_add_missing_foreign_key_indexes	107
735	2026_11_27_103201_add_stream_type_to_channels_table	107
736	2026_12_01_082628_add_cache_prefetch_to_playlists_table	107
737	2026_12_02_115018_create_rust_failed_jobs_table	107
738	2026_12_07_203032_widen_post_process_logs_message	107
739	2026_12_11_090000_add_two_factor_columns_to_users_table	107
\.


--
-- Name: migrations_id_seq; Type: SEQUENCE SET; Schema: public; Owner: -
--

SELECT pg_catalog.setval('public.migrations_id_seq', 739, true);


--
-- PostgreSQL database dump complete
--

\unrestrict 9r5rSIttPo6l7THfNV1BeIAMQMezfjCWSQYetjnLsbNv3uN25OLvAjjB5GWr69D

