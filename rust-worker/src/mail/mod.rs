//! The editor's emails (`app/Mail`) and the `smtp` mailer that sends them. The views are under
//! `resources/views/mail`, embedded in the binary as the `editor` namespace.

mod smtp;

use laravel::mail::{Mailable, Message};
use laravel::view::{View, view};
use serde::Serialize;

pub use smtp::{SmtpSettings, SmtpTransport};

/// `config('dev.docs_url')`, linked from every email's footer.
const DOCS_URL: &str = "https://m3ue.sparkison.dev";

/// An `editor::mail.*` view's data: the email's own, and what the layout shows.
#[derive(Serialize)]
struct MailData<T: Serialize> {
    #[serde(flatten)]
    data: T,
    app_url: String,
    docs_url: &'static str,
    locale: String,
}

/// An `editor::mail.*` view.
fn mail_view(name: &str, data: impl Serialize) -> View {
    view(
        format!("editor::mail.{name}"),
        MailData {
            data,
            app_url: crate::config::editor()
                .app_url
                .unwrap_or_else(|| "http://localhost".into()),
            docs_url: DOCS_URL,
            locale: crate::support::lang::locale().replace('_', "-"),
        },
    )
}

/// `AlertMail`: a forwarded log line or job failure. The text part is the body as written, and
/// the HTML part shows it preformatted, so neither treats it as markup.
pub struct AlertMail {
    pub subject: String,
    pub body: String,
}

impl Mailable for AlertMail {
    fn build(&self) -> laravel::Result<Message> {
        Ok(Message::new()
            .subject(&self.subject)
            .html(mail_view("alert", AlertData { body: &self.body }))
            .text(&self.body))
    }
}

/// `PostProcessMail`: a post process's email, with the variables it chose (name and value, in
/// the order the post process lists them).
pub struct PostProcessMail {
    pub subject: String,
    pub body: String,
    pub variables: Vec<(String, String)>,
}

impl Mailable for PostProcessMail {
    fn build(&self) -> laravel::Result<Message> {
        Ok(Message::new().subject(&self.subject).view(mail_view(
            "post_process",
            PostProcessData {
                body: &self.body,
                variables: &self.variables,
            },
        )))
    }
}

/// `SmtpTestMail`: Settings > SMTP's test email, to `to`.
pub struct SmtpTestMail {
    pub to: String,
}

impl SmtpTestMail {
    /// `SmtpTestMail::SUBJECT`.
    pub const SUBJECT: &str = "Test Email from m3u editor";
}

impl Mailable for SmtpTestMail {
    fn build(&self) -> laravel::Result<Message> {
        Ok(Message::new()
            .to(self.to.as_str())
            .subject(Self::SUBJECT)
            .view(mail_view("smtp_test", serde_json::Map::new())))
    }
}

#[derive(Serialize)]
struct AlertData<'a> {
    body: &'a str,
}

#[derive(Serialize)]
struct PostProcessData<'a> {
    body: &'a str,
    variables: &'a [(String, String)],
}

#[cfg(test)]
mod tests {
    use laravel::config::Env;

    use super::*;

    #[tokio::test]
    async fn renders_the_editor_emails() {
        let app = crate::app::configure().replace_env(Env::default()).create();
        app.scope(async || {
            let alert = laravel::mail::render(AlertMail {
                subject: "Alert".into(),
                body: "line_one\n<b>two</b> & _three_".into(),
            })
            .unwrap();
            let html = alert.html().unwrap();
            assert!(
                html.contains(">line_one\n&lt;b&gt;two&lt;/b&gt; &amp; _three_</pre>"),
                "{html}"
            );
            assert!(html.contains(">Sent by your M3U Editor instance. <a href=\"https://m3ue.sparkison.dev\""));
            assert!(html.contains("<span class=\"brand-name\""));
            assert_eq!(alert.text(), Some("line_one\n<b>two</b> & _three_"));
            assert_eq!(alert.subject(), "Alert");

            let test = laravel::mail::render(SmtpTestMail {
                to: "me@example.test".into(),
            })
            .unwrap();
            assert_eq!(test.subject(), "Test Email from m3u editor");
            assert!(
                test.html()
                    .unwrap()
                    .contains("This is a test email to verify your SMTP settings.")
            );

            let post_process = laravel::mail::render(PostProcessMail {
                subject: "Synced".into(),
                body: "Sync completed for \"Playlist\".".into(),
                variables: vec![("name".into(), "Playlist".into()), ("id".into(), "7".into())],
            })
            .unwrap();
            let html = post_process.html().unwrap();
            assert!(
                html.contains(">Sync completed for &quot;Playlist&quot;.</h2>"),
                "{html}"
            );
            let name = html.find(">name</th>").unwrap();
            assert!(name < html.find(">id</th>").unwrap(), "variables keep their order");
            assert!(html.contains(">Playlist</td>"));
            let text = post_process.text().unwrap();
            assert!(text.contains("Sync completed") && text.contains("Playlist"), "{text}");

            let empty = laravel::mail::render(PostProcessMail {
                subject: "Synced".into(),
                body: "Done".into(),
                variables: Vec::new(),
            })
            .unwrap();
            assert!(!empty.html().unwrap().contains("Variables"));
        })
        .await;
    }
}
