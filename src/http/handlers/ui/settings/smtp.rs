//! Settings > SMTP (`ManageSmtpSettings`): the server emails go out through, and a test email
//! sent with the values entered (saved or not).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::Value;

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::{Field, FieldAction, Form, FormSection, FormTab, Icon, Method, toast};
use crate::mail::{SmtpSettings, SmtpTestMail, SmtpTransport};
use crate::models::User;
use crate::support::settings::GeneralSettings;

/// The fields the test email sends.
const SMTP_FIELDS: [&str; 6] = [
    "smtp_host",
    "smtp_port",
    "smtp_username",
    "smtp_password",
    "smtp_encryption",
    "smtp_from_address",
];

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for name in SMTP_FIELDS {
        values.insert(name.to_owned(), stored(&settings, name, Value::Null));
    }

    let mut sends = SMTP_FIELDS.to_vec();
    sends.push("to_email");
    let form = Form {
        url: "/settings/smtp".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "smtp",
            "SMTP",
            vec![
                FormSection::new(
                    Some("SMTP Settings"),
                    vec![
                        Field::text("smtp_host", "SMTP Host")
                            .placeholder("Enter SMTP Host")
                            .help("Required to send emails."),
                        Field::number("smtp_port", "SMTP Port", None, None)
                            .placeholder("Enter SMTP Port")
                            .help("Required to send emails."),
                        Field::text("smtp_username", "SMTP Username")
                            .placeholder("Enter SMTP Username")
                            .help("Required to send emails, if your provider requires authentication."),
                        Field::password("smtp_password", "SMTP Password")
                            .placeholder("Enter SMTP Password")
                            .help("Required to send emails, if your provider requires authentication."),
                        Field::select(
                            "smtp_encryption",
                            "SMTP Encryption",
                            [
                                ("tls".to_owned(), "TLS".to_owned()),
                                ("ssl".to_owned(), "SSL".to_owned()),
                            ],
                        )
                        .placeholder("Select encryption type (optional)"),
                        Field::email("smtp_from_address", "SMTP From Address")
                            .placeholder("Enter SMTP From Address")
                            .help(
                                r#"The "From" email address for outgoing emails. Defaults to no-reply@m3u-editor.dev."#,
                            ),
                    ],
                )
                .description("Configure SMTP settings to send emails from the application.")
                .columns(2),
                FormSection::new(
                    Some("Send Test Email"),
                    vec![
                        Field::email("to_email", "To Email Address")
                            .placeholder("Enter To Email Address")
                            .help("A test email will be sent to this address using the entered SMTP settings."),
                        Field::buttons_row(
                            "test_email_actions",
                            vec![
                                FieldAction::new("send_test_email", "Send Test Email", "/settings/smtp/test-email")
                                    .icon(Icon::Send)
                                    .sends(&sends),
                            ],
                        )
                        .column_span_full(),
                    ],
                ),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    Ok(SettingsPage {
        title: "SMTP".into(),
        page: "smtp".into(),
        form,
        header_actions: Vec::new(),
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct SmtpForm {
    #[validate(required_with(smtp_port), label = "SMTP Host")]
    smtp_host: Sometimes<Option<String>>,
    #[validate(required_with(smtp_host), label = "SMTP Port")]
    smtp_port: Sometimes<Option<i64>>,
    #[validate(required_with(smtp_password), label = "SMTP Username")]
    smtp_username: Sometimes<Option<String>>,
    #[validate(required_with(smtp_username), label = "SMTP Password")]
    smtp_password: Sometimes<Option<String>>,
    #[validate(one_of(["tls", "ssl"]), label = "SMTP Encryption")]
    smtp_encryption: Sometimes<Option<String>>,
    #[validate(email, label = "SMTP From Address")]
    smtp_from_address: Sometimes<Option<String>>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<SmtpForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let mut changes = Changes::default();
    changes.put("smtp_host", &input.smtp_host);
    changes.put("smtp_port", &input.smtp_port);
    changes.put("smtp_username", &input.smtp_username);
    changes.put("smtp_password", &input.smtp_password);
    changes.put("smtp_encryption", &input.smtp_encryption);
    changes.put("smtp_from_address", &input.smtp_from_address);
    changes.save().await?;
    Ok(Redirect::back())
}

/// What "Send Test Email" sends: the entered SMTP values and the address to send to.
#[laravel::input]
#[validate(anyone)]
pub struct TestEmailInput {
    smtp_host: Option<String>,
    smtp_port: Option<Value>,
    smtp_username: Option<String>,
    smtp_password: Option<String>,
    smtp_encryption: Option<String>,
    smtp_from_address: Option<String>,
    to_email: Option<String>,
}

/// "Send Test Email": the test email through the entered (possibly unsaved) server.
pub async fn test_email(user: Authenticated<User>, Valid(input): Valid<TestEmailInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let text = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
    let port = match input.smtp_port {
        Some(Value::Number(port)) => port.as_u64(),
        Some(Value::String(port)) => port.trim().parse().ok(),
        _ => None,
    };
    let smtp = SmtpSettings {
        host: text(input.smtp_host),
        port: port.and_then(|port| u16::try_from(port).ok()).filter(|port| *port != 0),
        username: text(input.smtp_username),
        password: text(input.smtp_password),
        encryption: text(input.smtp_encryption),
        from_address: text(input.smtp_from_address),
    };
    // Username and password are only needed when the provider asks for them
    if !smtp.is_configured() {
        toast(
            "error",
            "Missing SMTP Fields",
            Some("Please fill in all required SMTP fields before sending a test email."),
        )?;
        return Ok(Redirect::back());
    }
    let Some(to) = text(input.to_email).filter(|to| to.parse::<lettre::Address>().is_ok()) else {
        let message = crate::support::lang::trans(
            "The :attribute field must be a valid email address.",
            &[("attribute", &crate::support::lang::get("To Email Address"))],
        );
        toast("error", "Error Sending Test Email", Some(&message))?;
        return Ok(Redirect::back());
    };
    let sent = match laravel::mail::render(SmtpTestMail { to: to.clone() }) {
        Ok(email) => SmtpTransport::send_with(&smtp, &email).await.map(|_| ()),
        Err(error) => Err(error),
    };
    match sent {
        Ok(()) => toast(
            "success",
            "Test Email Sent",
            Some(&format!("Test email sent successfully to {to}")),
        )?,
        Err(error) => toast("error", "Error Sending Test Email", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}
