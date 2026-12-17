//! The `smtp` mailer: the editor's Settings > SMTP (`SmtpMailService`) over `lettre`, since the
//! framework ships no SMTP transport. The settings are read on every send, as PHP's `apply()`
//! does before each email, so a changed server takes effect without a restart.

use std::net::Ipv4Addr;
use std::time::Duration;

use laravel::mail::{Address, Email, SentMessage, Transport};
use lettre::message::header::{ContentType, HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

use crate::support::settings::GeneralSettings;

/// `SmtpMailService::DEFAULT_FROM_ADDRESS`.
pub const DEFAULT_FROM_ADDRESS: &str = "no-reply@m3u-editor.dev";

/// `SmtpMailService::FROM_NAME`.
pub const FROM_NAME: &str = "m3u editor";

/// How long a connection or reply may take: PHP's `default_socket_timeout`, which Symfony's
/// SMTP stream uses when the mailer sets no timeout.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The SMTP settings (the `smtp_*` General Settings).
#[derive(Debug, Clone, Default)]
pub struct SmtpSettings {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub encryption: Option<String>,
    pub from_address: Option<String>,
}

impl SmtpSettings {
    pub fn from_settings(settings: &GeneralSettings) -> Self {
        let text = |name: &str| settings.string(name).filter(|value| !value.is_empty());
        Self {
            host: text("smtp_host"),
            port: text("smtp_port")
                .and_then(|port| port.parse().ok())
                .filter(|port| *port != 0),
            username: text("smtp_username"),
            password: text("smtp_password"),
            encryption: text("smtp_encryption"),
            from_address: text("smtp_from_address"),
        }
    }

    pub async fn load() -> laravel::Result<Self> {
        Ok(Self::from_settings(&GeneralSettings::load().await?))
    }

    /// `SmtpMailService::isConfigured()`: a host and a port.
    pub fn is_configured(&self) -> bool {
        self.host.is_some() && self.port.is_some()
    }

    /// The sender every email gets (`apply()` sets `mail.from`).
    pub fn from(&self) -> Address {
        Address::new(self.from_address.as_deref().unwrap_or(DEFAULT_FROM_ADDRESS)).with_name(FROM_NAME)
    }

    /// How the connection is secured. `ssl` (or port 465) wraps it in TLS from the start, `tls`
    /// requires STARTTLS, and no setting upgrades with STARTTLS when the server offers it.
    /// `SmtpMailService::apply()` maps the setting to the same scheme and `require_tls`
    /// (Laravel's own transport ignores an `encryption` key).
    fn tls(&self, host: &str) -> laravel::Result<Tls> {
        let parameters = TlsParameters::new(host.to_string()).map_err(smtp_error)?;
        Ok(match self.encryption.as_deref() {
            Some("ssl") => Tls::Wrapper(parameters),
            _ if self.port == Some(465) => Tls::Wrapper(parameters),
            Some("tls") => Tls::Required(parameters),
            _ => Tls::Opportunistic(parameters),
        })
    }
}

/// Sends through the SMTP server in the settings.
pub struct SmtpTransport;

impl Transport for SmtpTransport {
    async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
        Self::send_with(&SmtpSettings::load().await?, email).await
    }
}

impl SmtpTransport {
    /// Send through the server in `settings`.
    pub async fn send_with(settings: &SmtpSettings, email: &Email) -> laravel::Result<SentMessage> {
        let (Some(host), Some(port)) = (settings.host.as_deref(), settings.port) else {
            return Err(laravel::Error::msg("SMTP isn't configured (Settings > SMTP)"));
        };

        let mut transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(port)
            .tls(settings.tls(host)?)
            .hello_name(hello_name())
            .timeout(Some(TIMEOUT));
        if let Some(username) = &settings.username {
            transport = transport.credentials(Credentials::new(
                username.clone(),
                settings.password.clone().unwrap_or_default(),
            ));
        }

        let message = message(email, settings)?;
        transport.build().send(message).await.map_err(smtp_error)?;

        Ok(SentMessage::default())
    }
}

/// The MIME message for a rendered email, from the settings' sender.
fn message(email: &Email, settings: &SmtpSettings) -> laravel::Result<lettre::Message> {
    if !email.attachments().is_empty() {
        return Err(laravel::Error::msg("the SMTP transport doesn't send attachments"));
    }

    let mut builder = lettre::Message::builder()
        .from(mailbox(&settings.from())?)
        .subject(email.subject())
        .message_id(Some(format!("<{}@{}>", email.id(), message_id_domain(settings))));
    for address in email.to() {
        builder = builder.to(mailbox(address)?);
    }
    for address in email.cc() {
        builder = builder.cc(mailbox(address)?);
    }
    for address in email.bcc() {
        builder = builder.bcc(mailbox(address)?);
    }
    for address in email.reply_to() {
        builder = builder.reply_to(mailbox(address)?);
    }
    for (name, value) in email.headers() {
        let name = HeaderName::new_from_ascii(name.clone()).map_err(smtp_error)?;
        builder = builder.raw_header(HeaderValue::new(name, value.clone()));
    }

    let text = |body: &str| {
        SinglePart::builder()
            .header(ContentType::TEXT_PLAIN)
            .body(body.to_string())
    };
    let html = |body: &str| {
        SinglePart::builder()
            .header(ContentType::TEXT_HTML)
            .body(body.to_string())
    };
    let message = match (email.text(), email.html()) {
        (Some(plain), Some(markup)) => builder.multipart(
            MultiPart::alternative()
                .singlepart(text(plain))
                .singlepart(html(markup)),
        ),
        (None, Some(markup)) => builder.singlepart(html(markup)),
        (plain, None) => builder.singlepart(text(plain.unwrap_or_default())),
    };

    message.map_err(smtp_error)
}

fn mailbox(address: &Address) -> laravel::Result<Mailbox> {
    let email = address.email().parse().map_err(smtp_error)?;
    Ok(Mailbox::new(address.name().map(str::to_string), email))
}

/// The domain the server is greeted with (`mail.mailers.smtp.local_domain`): `MAIL_EHLO_DOMAIN`'s
/// default, `APP_URL`'s host, else the `[127.0.0.1]` Symfony falls back to.
fn hello_name() -> ClientId {
    app_url_host().map_or(ClientId::Ipv4(Ipv4Addr::LOCALHOST), ClientId::Domain)
}

/// Symfony names message IDs after the sender's domain.
fn message_id_domain(settings: &SmtpSettings) -> String {
    settings
        .from()
        .email()
        .rsplit_once('@')
        .map_or_else(|| "localhost".to_string(), |(_, domain)| domain.to_string())
}

fn app_url_host() -> Option<String> {
    let url = crate::config::editor()
        .app_url
        .unwrap_or_else(|| "http://localhost".into());
    crate::support::php_url::parts(&url)
        .host
        .filter(|host| !host.is_empty())
}

fn smtp_error(error: impl std::fmt::Display) -> laravel::Error {
    laravel::Error::msg(format!("SMTP: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(encryption: Option<&str>, port: u16) -> SmtpSettings {
        SmtpSettings {
            host: Some("smtp.example.com".into()),
            port: Some(port),
            encryption: encryption.map(str::to_string),
            ..SmtpSettings::default()
        }
    }

    #[test]
    fn encryption_picks_the_tls_mode() {
        let mode = |encryption, port| match settings(encryption, port).tls("smtp.example.com").unwrap() {
            Tls::Wrapper(_) => "wrapper",
            Tls::Required(_) => "required",
            Tls::Opportunistic(_) => "opportunistic",
            Tls::None => "none",
        };

        assert_eq!(mode(Some("ssl"), 587), "wrapper");
        assert_eq!(mode(None, 465), "wrapper");
        assert_eq!(mode(Some("tls"), 465), "wrapper");
        assert_eq!(mode(Some("tls"), 587), "required");
        assert_eq!(mode(None, 25), "opportunistic");
    }

    #[test]
    fn the_sender_defaults_like_php() {
        let from = SmtpSettings::default().from();
        assert_eq!(from.email(), DEFAULT_FROM_ADDRESS);
        assert_eq!(from.name(), Some(FROM_NAME));
        assert!(!SmtpSettings::default().is_configured());
        assert!(settings(None, 25).is_configured());
    }
}
