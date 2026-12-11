use laravel::config::mail::MailerConfig;
use laravel::foundation::ApplicationBuilder;
use laravel::{Application, inertia, model};
use laravel_horizon::{Balance, HorizonServiceProvider, SupervisorConfig};
use laravel_rust_wayfinder::WayfinderServiceProvider;

use crate::http::ui::HandleInertiaRequests;
use crate::models::User;

/// The key Laravel Echo connects with: fixed, since the editor's compiled `echo.js` carries it
/// (as `config/broadcasting.php` and `config/reverb.php` do on the PHP side).
pub const REVERB_APP_KEY: &str = "5e2a227aacd3bc04713e595428195896617947b8f5ec11db31029abd13b13538";

/// The worker's application: its jobs, the `horizon` master that runs them, the Reverb server
/// (`reverb:start`), the editor's public routes and the UI (`serve`), and its email over the
/// SMTP settings.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_config(|config, _| {
            for app in &mut config.reverb.apps {
                app.key = REVERB_APP_KEY.into();
            }
            // Every email goes through Settings > SMTP, from its sender (`SmtpMailService::apply()`).
            config.mail.add_mailer("smtp", MailerConfig::custom("smtp"));
            config.mail.default = "smtp".into();
            config.mail.from = crate::mail::SmtpSettings::default().from();
            // The editor's session cookie has the name `APP_NAME` gives this one too
            config.session.cookie = "m3u_editor_ui_session".into();
            crate::http::ui::auth::configure(config.section_mut::<laravel_fortify::FortifyConfig>());
            crate::http::api_docs::configure(config);
        })
        .with_auth(|auth, config| {
            auth.session::<model::Users<User>>();
            laravel_fortify::pages::<User>(auth, config);
        })
        .with_services(|app| {
            app.mail().extend("smtp", async |_, _| Ok(crate::mail::SmtpTransport));
        })
        .with_views(|views, _| {
            // Embedded, since the worker runs from a directory without the source tree.
            views.namespace("editor", laravel::embed!("resources/views"));
            views.minijinja(|environment| {
                environment.add_function("__", |key: String| crate::support::lang::get(&key));
            });
        })
        .with_providers(|providers| {
            providers.add(HorizonServiceProvider::new().configure(supervisors));
            providers.add(laravel_impersonate::ImpersonateServiceProvider);
            providers.add(crate::http::ui::auth::fortify());
            providers.add(crate::http::api_docs::provider());
            // Typed routes for the UI's handlers only: the public routes aren't linked from pages
            providers.add(WayfinderServiceProvider::new().except([
                "app::http::aiostreams_proxy",
                "app::http::api_docs",
                "app::http::client_api",
                "app::http::dispatcharr",
                "app::http::dvr_api",
                "app::http::dvr_callback",
                "app::http::dvr_stream",
                "app::http::epg",
                "app::http::epg_api",
                "app::http::files",
                "app::http::hdhr",
                "app::http::images",
                "app::http::media_proxy",
                "app::http::network",
                "app::http::panel",
                "app::http::playlist",
                "app::http::proxy_callback",
                "app::http::sanctum_api",
                "app::http::stream",
                "app::http::tv_api",
                "app::http::xtream",
                "app::http::ui::build",
                "app::http::ui::not_ported",
                "laravel_fortify",
                "laravel_openapi",
                "laravel_horizon",
            ]));
        })
        .with_middleware(|middleware, _| {
            crate::http::middleware(middleware);
            middleware.web(|web| {
                web.append(crate::http::ui::auth::auto_login);
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_routing(|routing, _| {
            routing.routes(crate::http::routes).web(crate::http::ui::routes);
        })
}

/// `config/horizon.php` for the Rust queues, named apart from the PHP master's supervisors
/// (the job monitor lists both masters under the same prefix): one auto-balanced supervisor,
/// one for DVR post-processing and one for cached content downloads, so an hour-long
/// recording or download can't hold up import and sync work, and a single-process one for
/// SchedulesDirect syncs (gone with `SCHEDULES_DIRECT_ENABLED` false). Like the editor's `dvr-queue`
/// and `cache-queue`, they take their sizes from `HORIZON_DVR_MAX_PROCESSES` and
/// `HORIZON_CACHE_MAX_PROCESSES`, and the download one goes when `CACHED_CONTENT_ENABLED` is
/// false.
fn supervisors(horizon: &mut laravel_horizon::HorizonConfig) {
    // The crate's stock `production` and `local` supervisors work `default`, the PHP queue
    horizon.defaults.clear();
    horizon.environments.clear();
    let mut supervisors = vec![(
        "rust-queue",
        SupervisorConfig::new()
            .connection("redis")
            .queue([crate::config::queue_name()])
            .balance(Balance::Auto)
            .min_processes(1)
            .max_processes(crate::config::env_number("RUST_WORKER_MAX_PROCESSES", 2))
            .balance_max_shift(1)
            .balance_cooldown(3)
            .memory(crate::config::env_number("RUST_WORKER_MEMORY", 512)),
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
            .memory(crate::config::env_number("RUST_WORKER_MEMORY", 512)),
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
                .memory(crate::config::env_number("RUST_WORKER_MEMORY", 512)),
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
                .memory(crate::config::env_number("RUST_WORKER_MEMORY", 512)),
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
                .memory(crate::config::env_number("RUST_WORKER_MEMORY", 512)),
        ));
    }
    horizon.environment("*", supervisors);
}
