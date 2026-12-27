use laravel::config::mail::MailerConfig;
use laravel::foundation::ApplicationBuilder;
use laravel::{Application, inertia, model};
use laravel_horizon::{Balance, HorizonServiceProvider, SupervisorConfig};
use laravel_rust_wayfinder::WayfinderServiceProvider;

use crate::http::handlers::ui::HandleInertiaRequests;
use crate::models::User;

laravel::db::migrations!(fn migrations = "database/migrations");

/// The oldest version a database may be upgraded or restored from, v0.14.0, by its last
/// migration: the PHP migrations after it are ported to `database/migrations`, the ones before
/// aren't.
pub const UPGRADE_BASELINE_MIGRATION: &str = "2026_10_28_081405_add_auto_sort_categories_to_playlists";

/// The key Laravel Echo connects with: fixed, since the editor's compiled `echo.js` carries it
/// (as `config/broadcasting.php` and `config/reverb.php` do on the PHP side).
pub const REVERB_APP_KEY: &str = "5e2a227aacd3bc04713e595428195896617947b8f5ec11db31029abd13b13538";

/// The worker's application: its jobs, the Horizon master that runs them (`app:horizon`), the
/// Reverb server (`reverb:start`), the editor's public routes and the UI (`serve`), and its email
/// over the SMTP settings.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        // The editor's schema, squashed from the PHP migrations, then the migrations since: the
        // PHP ones after v0.14.0 ported for upgraded databases (under their PHP names, which the
        // squashed schema already lists) and the Rust app's own
        .with_schema(laravel::db::schema!("database/schema"))
        .with_migrations(migrations())
        .with_config(|config, env| {
            for app in &mut config.reverb.apps {
                app.key = REVERB_APP_KEY.into();
            }
            // `reverb:start` listens on `REVERB_SERVER_PORT`, else on `REVERB_PORT`, where the
            // app publishes to it (below), rather than the framework's 8080. The container passes
            // supervisord's `--port`; in development, `npm run dev:reverb` relies on this.
            if env.get::<u16>("REVERB_SERVER_PORT").is_none() {
                config.reverb.port = env.get::<u16>("REVERB_PORT").unwrap_or(36800);
            }
            // Broadcasts (the bell's notifications, TV pushes) publish to the Reverb server that
            // runs beside the app, on `REVERB_PORT` over loopback, once start-container (or the
            // .env) gives it an app ID and secret, unless `BROADCAST_CONNECTION` picks another
            // connection. The framework's default is `discard`.
            let explicit = env
                .get::<String>("BROADCAST_CONNECTION")
                .is_some_and(|name| !name.is_empty());
            let app_id = env.get::<String>("REVERB_APP_ID").filter(|id| !id.is_empty());
            let secret = env
                .get::<String>("REVERB_APP_SECRET")
                .filter(|secret| !secret.is_empty());
            if let (false, Some(app_id), Some(secret)) = (explicit, app_id, secret) {
                let port = env.get::<u16>("REVERB_PORT").unwrap_or(36800);
                config.broadcasting.add_connection(
                    "reverb",
                    laravel::config::broadcasting::Reverb::new(app_id, REVERB_APP_KEY, secret)
                        .endpoint(format!("http://127.0.0.1:{port}")),
                );
                config.broadcasting.default = "reverb".into();
            }
            // The framework's cache (unique jobs' locks, the counts and lookups it keeps) is in
            // Redis, which the UI and the Horizon workers share. The framework's default,
            // `memory`, is each process's own (the tests keep it, `testing::configure()`).
            config.cache.default = "redis".into();
            // Sessions are in Redis too, as the PHP app's were: the framework's default, the
            // encrypted cookie, loses any session over the browsers' 4 KB (a form state an action
            // fills, such as a media server's discovered libraries). Tests keep theirs in memory.
            config.session.driver = laravel::config::session::Driver::Redis;
            // Every email goes through Settings > SMTP, from its sender (`SmtpMailService::apply()`).
            config.mail.add_mailer("smtp", MailerConfig::custom("smtp"));
            config.mail.default = "smtp".into();
            config.mail.from = crate::mail::SmtpSettings::default().from();
            // The editor's session cookie has the name `APP_NAME` gives this one too
            config.session.cookie = "m3u_editor_ui_session".into();
            let editor = config.section::<crate::config::editor::Editor>().clone();
            crate::http::handlers::ui::account::auth::configure(
                config.section_mut::<laravel_fortify::FortifyConfig>(),
                &editor,
            );
            crate::http::handlers::api_docs::configure(config);
            // Sanctum's settings (`config/sanctum.php`), which the API Tokens page creates tokens
            // with; its provider isn't registered, since the editor doesn't use its guard or routes
            config.discover("laravel_sanctum", env);
            // Besides the channels `LOG_CHANNEL` lists (stderr, which the container's logs
            // collect), every line goes to a daily file in the editor's log directory, as the PHP
            // app's did, in JSON lines that Debug Logs reads
            config.logging.level = quiet_redis(&config.logging.level);
            for channel in &mut config.logging.channels {
                channel.level = channel.level.as_ref().map(quiet_redis);
            }
            let base = crate::support::version::base_path_in(config);
            config.logging.path = config.section::<crate::config::editor::Editor>().log_dir_under(&base);
            config
                .logging
                .channels
                .retain(|channel| channel.destination != laravel::config::logging::Destination::Daily);
            config
                .logging
                .channels
                .push(laravel::config::logging::LogChannel::daily().format(laravel::config::logging::LogFormat::Json));
        })
        .with_auth(|auth, config| {
            auth.session::<model::Users<User>>();
            laravel_fortify::pages::<User>(auth, config);
        })
        .with_services(|app| {
            app.mail().extend("smtp", async |_, _| Ok(crate::mail::SmtpTransport));
            app.instance(crate::support::plugin_hooks::PluginHooks::default());
            app.social()
                .extend("oidc", crate::http::handlers::ui::account::oidc::Oidc::new);
        })
        .with_views(|views, _| {
            // Embedded, since the worker runs from a directory without the source tree.
            views.namespace("editor", laravel::embed!("resources/views"));
        })
        .with_providers(|providers| {
            providers.add(HorizonServiceProvider::new().configure(supervisors));
            providers.add(laravel_impersonate::ImpersonateServiceProvider);
            providers.add(crate::http::handlers::ui::account::auth::fortify());
            providers.add(crate::http::handlers::api_docs::provider());
            // Typed routes for the UI's handlers only: the public routes aren't linked from pages
            providers.add(WayfinderServiceProvider::new().except([
                "app::http::handlers::aiostreams_proxy",
                "app::http::handlers::api_docs",
                "app::http::handlers::client_api",
                "app::http::handlers::dispatcharr",
                "app::http::handlers::dvr_api",
                "app::http::handlers::dvr_callback",
                "app::http::handlers::dvr_stream",
                "app::http::handlers::epg",
                "app::http::handlers::epg_api",
                "app::http::handlers::files",
                "app::http::handlers::hdhr",
                "app::http::handlers::images",
                "app::http::handlers::media_proxy",
                "app::http::handlers::network",
                "app::http::handlers::playlist",
                "app::http::handlers::proxy_callback",
                "app::http::handlers::sanctum_api",
                "app::http::handlers::stream",
                "app::http::handlers::tv_api",
                "app::http::handlers::xtream",
                "app::http::handlers::ui::build",
                "app::http::handlers::ui::not_ported",
                "laravel_fortify",
                "laravel_openapi",
                "laravel_horizon",
            ]));
        })
        .with_middleware(|middleware, _| {
            crate::http::middleware(middleware);
            middleware.web(|web| {
                web.append(crate::http::handlers::ui::account::auth::auto_login);
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_routing(|routing, config| {
            let upload_limit = crate::http::handlers::ui::uploads::limit(config);
            // The container's health check (Docker's HEALTHCHECK, compose healthchecks)
            routing
                .health("/up")
                .routes(crate::http::routes)
                .web(move |route| crate::http::handlers::ui::routes(route, upload_limit))
                .channels(crate::http::channels::routes);
        })
}

/// `config/horizon.php` for the Rust queues, named apart from the PHP master's supervisors
/// (the job monitor lists both masters under the same prefix): one auto-balanced supervisor,
/// one for DVR post-processing and one for cached content downloads, so an hour-long
/// recording or download can't hold up import and sync work, and a single-process one for
/// SchedulesDirect syncs (gone with `SCHEDULES_DIRECT_ENABLED` false). Like the editor's `dvr-queue`
/// and `cache-queue`, they take their sizes from `HORIZON_DVR_MAX_PROCESSES` and
/// `HORIZON_CACHE_MAX_PROCESSES`, and the download one goes when `CACHED_CONTENT_ENABLED` is
/// false. `app:horizon` (`src/console/horizon.rs`) starts the DVR, download, AIOStreams and
/// SchedulesDirect ones only once their queue has a job.
fn supervisors(horizon: &mut laravel_horizon::HorizonConfig) {
    // `config/horizon.php`'s path, which leaves `/horizon` to the queue monitor's redirect
    if std::env::var("HORIZON_PATH").is_err() {
        horizon.path = "laravel-horizon".to_owned();
    }
    // The master runs no jobs, but this binary starts at about 70 MB, over PHP's 64
    horizon.memory_limit = crate::config::env_number("HORIZON_MEMORY_LIMIT", 256);
    // The crate's stock `production` and `local` supervisors work `default`, the PHP queue
    horizon.defaults.clear();
    horizon.environments.clear();
    // Each `timeout` is the longest job its queue works: a worker scaled down or over its
    // `memory` is killed that long after it's told to stop, so a shorter one kills a job mid-run
    // (the PHP supervisors' `timeout`s; the Rust queue also works the six-hour scrubber scans)
    let mut supervisors = vec![(
        "rust-queue",
        SupervisorConfig::new()
            .connection("redis")
            .queue([crate::config::queue_name()])
            .balance(Balance::Auto)
            .min_processes(1)
            .max_processes(crate::config::env_number("HORIZON_QUEUE_MAX_PROCESSES", 2))
            .balance_max_shift(1)
            .balance_cooldown(3)
            .memory(crate::config::env_number("HORIZON_QUEUE_MEMORY", 512))
            .timeout(6 * 60 * 60),
    )];
    supervisors.push((
        "rust-dvr-queue",
        SupervisorConfig::new()
            .connection("redis")
            .queue([crate::config::dvr_queue_name()])
            .balance(Balance::Auto)
            .min_processes(1)
            .max_processes(crate::config::env_number("HORIZON_DVR_MAX_PROCESSES", 4))
            .balance_max_shift(1)
            .balance_cooldown(3)
            .memory(crate::config::env_number("HORIZON_QUEUE_MEMORY", 512))
            .timeout(60 * 60),
    ));
    if crate::config::cached_content_enabled() {
        supervisors.push((
            "rust-cache-queue",
            SupervisorConfig::new()
                .connection("redis")
                .queue([crate::config::cache_queue_name()])
                .balance(Balance::Auto)
                .min_processes(1)
                .max_processes(crate::config::env_number("HORIZON_CACHE_MAX_PROCESSES", 4))
                .balance_max_shift(1)
                .balance_cooldown(3)
                .memory(crate::config::env_number("HORIZON_QUEUE_MEMORY", 512))
                .timeout(65 * 60),
        ));
    }
    // The editor's `aiostreams-queue`: AIOStreams resolves, gone with `AIOSTREAMS_ENABLED` false
    if crate::config::aiostreams_enabled() {
        supervisors.push((
            "rust-aiostreams-queue",
            SupervisorConfig::new()
                .connection("redis")
                .queue([crate::config::aiostreams_queue_name()])
                .balance(Balance::Auto)
                .min_processes(1)
                .max_processes(crate::config::env_number("HORIZON_AIOSTREAMS_MAX_PROCESSES", 2))
                .balance_max_shift(1)
                .balance_cooldown(3)
                .memory(crate::config::env_number("HORIZON_QUEUE_MEMORY", 512))
                .timeout(5 * 60),
        ));
    }
    // `m3u-editor-sd-queue`: SchedulesDirect syncs, one at a time unless raised
    if crate::config::schedules_direct_enabled() {
        supervisors.push((
            "rust-sd-queue",
            SupervisorConfig::new()
                .connection("redis")
                .queue([crate::config::schedules_direct_queue_name()])
                .balance(Balance::Simple)
                .min_processes(1)
                .max_processes(crate::config::env_number("HORIZON_SD_MAX_PROCESSES", 1))
                .memory(crate::config::env_number("HORIZON_QUEUE_MEMORY", 512))
                .timeout(125 * 60),
        ));
    }
    horizon.environment("*", supervisors);
}

/// Keeps the framework's Redis client, which logs every command at debug, at info under a plain
/// `debug` or `trace` level, so `LOG_LEVEL=debug` stays readable. A filter that names
/// `laravel::redis` itself (`debug,laravel::redis=debug`) is left as written.
fn quiet_redis(level: &laravel::config::logging::LogLevel) -> laravel::config::logging::LogLevel {
    let filter = level.as_str();
    let directives = || filter.split(',').map(str::trim);
    let verbose = directives().any(|directive| {
        !directive.contains('=') && (directive.eq_ignore_ascii_case("debug") || directive.eq_ignore_ascii_case("trace"))
    });
    if !verbose || directives().any(|directive| directive.starts_with("laravel::redis")) {
        return level.clone();
    }
    format!("{filter},laravel::redis=info")
        .parse()
        .unwrap_or_else(|_| level.clone())
}

#[cfg(test)]
mod tests {
    use super::{quiet_redis, supervisors};

    #[test]
    fn supervisors_let_a_stopped_worker_finish_its_longest_job() {
        let mut horizon = laravel_horizon::HorizonConfig::default();
        supervisors(&mut horizon);
        let timeouts: Vec<_> = horizon.environments["*"]
            .iter()
            .map(|(name, supervisor)| (name.as_str(), supervisor.timeout))
            .collect();

        assert!(timeouts.iter().all(|(_, timeout)| timeout.is_some()), "{timeouts:?}");
        // `media-server.sync` runs up to 126 minutes and `channel-scrubber.scan` six hours
        assert_eq!(timeouts[0], ("rust-queue", Some(6 * 60 * 60)));
    }

    fn quieted(filter: &str) -> String {
        quiet_redis(&filter.parse().unwrap()).to_string()
    }

    #[test]
    fn quiets_redis_under_a_plain_debug_or_trace_level() {
        assert_eq!(quieted("debug"), "debug,laravel::redis=info");
        assert_eq!(quieted("trace,app=warn"), "trace,app=warn,laravel::redis=info");
    }

    #[test]
    fn leaves_other_levels_and_named_redis_filters_alone() {
        assert_eq!(quieted("info"), "info");
        assert_eq!(quieted("warn,app=debug"), "warn,app=debug");
        assert_eq!(quieted("debug,laravel::redis=debug"), "debug,laravel::redis=debug");
    }
}
