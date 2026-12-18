//! Broadcasts publish to the Reverb server beside the app once it has an app ID and secret
//! (start-container always gives it both), rather than the framework's default `discard`.

use laravel::config::broadcasting::ConnectionConfig;

fn broadcasting(envs: &[(&str, &str)]) -> laravel::config::broadcasting::Broadcasting {
    let app = app::configure()
        .with_envs(envs.iter().map(|(name, value)| (name.to_string(), value.to_string())))
        .create();
    app.config().broadcasting.clone()
}

#[test]
fn broadcasts_go_to_the_local_reverb_server() {
    let config = broadcasting(&[
        ("REVERB_APP_ID", "editor"),
        ("REVERB_APP_SECRET", "secret"),
        ("REVERB_PORT", "6005"),
    ]);

    assert_eq!(config.default, "reverb");
    let Some(ConnectionConfig::Reverb(reverb)) = config.connections.get("reverb") else {
        panic!("no reverb connection");
    };
    assert_eq!(reverb.app_id, "editor");
    assert_eq!(reverb.key, app::REVERB_APP_KEY);
    assert_eq!(reverb.endpoint, "http://127.0.0.1:6005");
}

#[test]
fn an_explicit_connection_or_missing_credentials_keep_the_default() {
    let picked = broadcasting(&[
        ("REVERB_APP_ID", "editor"),
        ("REVERB_APP_SECRET", "secret"),
        ("BROADCAST_CONNECTION", "log"),
    ]);
    assert_eq!(picked.default, "log");

    // Blanked, since these builds read the .env, which may hold a secret
    assert_eq!(
        broadcasting(&[("REVERB_APP_ID", "editor"), ("REVERB_APP_SECRET", "")]).default,
        "discard"
    );
}

#[test]
fn the_reverb_server_listens_where_the_app_publishes() {
    let app = |envs: &[(&str, &str)]| {
        app::configure()
            .with_envs(envs.iter().map(|(name, value)| (name.to_string(), value.to_string())))
            .create()
            .config()
            .reverb
            .port
    };

    assert_eq!(app(&[("REVERB_PORT", "6005")]), 6005);
    assert_eq!(app(&[("REVERB_PORT", "6005"), ("REVERB_SERVER_PORT", "9000")]), 9000);
}
