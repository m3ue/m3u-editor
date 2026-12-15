use std::borrow::Cow;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use http::StatusCode;

use super::panic::Panic;
use crate::error::{Error, ErrorInternals as _};
use crate::html::escape;
use crate::http::Request;

const STYLE: &str = include_str!("page.css");

pub(super) fn simple(status: StatusCode, message: &str) -> String {
    let reason = crate::error::reason(status);

    format!(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{code} {reason}</title><style{nonce}>body{{margin:0}}{STYLE}</style></head><body><div class="laravel-error"><div class="center"><strong>{code}</strong><span>{shown}</span></div></div></body></html>"#,
        code = status.as_u16(),
        reason = escape(reason),
        shown = escape(message),
        nonce = nonce_attribute(),
    )
}

pub(super) fn debug(error: &Error, status: StatusCode, request: &Request) -> String {
    let location = error.location().map(ToString::to_string).unwrap_or_default();
    let message = escape(&error.to_string());

    format!(
        include_str!("renderer/page.html"),
        title = message,
        upstream_style = include_str!("renderer/dist/styles.css"),
        style = STYLE,
        script = include_str!("renderer/dist/scripts.js"),
        status_title = crate::error::reason(status),
        error_type = escape(error.type_name()),
        location = escape(&location),
        message = message,
        version = env!("CARGO_PKG_VERSION"),
        status = status.as_u16(),
        method = escape(request.method().as_str()),
        url = escape(&request.full_url()),
        diagnostics = diagnostics(error, &crate::config().app.base_path),
        context = request_context(request),
        nonce = nonce_attribute(),
    )
}

/// The request's Content Security Policy nonce as an attribute for the page's inline tags, so a
/// strict policy doesn't block them.
fn nonce_attribute() -> String {
    crate::view::current_csp_nonce()
        .map(|nonce| format!(r#" nonce="{}""#, escape(&nonce)))
        .unwrap_or_default()
}

fn diagnostics(error: &Error, base_path: &Path) -> String {
    let mut diagnostics = String::new();

    // A panic's own location is where it happened, which its backtrace only leads to...
    let frame = (!error.is::<Panic>())
        .then(|| application_frame(error, base_path))
        .flatten()
        .map(|(path, line, source)| ("Application frame", path.display().to_string(), line, Some(source)))
        .or_else(|| {
            let (file, line) = super::origin(error)?;
            let title = if error.is::<Panic>() {
                "Panic location"
            } else {
                "Caller location"
            };
            Some((title, file.to_owned(), line, read(&base_path.join(file))))
        });
    if let Some((title, path, line, source)) = frame {
        diagnostics.push_str(&source_panel(
            title,
            source.as_deref(),
            &path,
            Some(line as usize),
            "rust",
        ));
    }

    if let Some(template) = error.downcast_ref::<crate::view::TemplateError>() {
        let contents = template
            .file_contents()
            .map(Cow::Borrowed)
            .or_else(|| read(template.path()).map(Cow::Owned));
        diagnostics.push_str(&source_panel(
            "Template",
            contents.as_deref(),
            &template.path().display().to_string(),
            template.line_number(),
            "text",
        ));
    }

    let mut causes = error.chain().skip(1).peekable();
    if causes.peek().is_some() {
        diagnostics.push_str(r#"<div class="flex flex-col gap-3"><h2 class="text-lg font-semibold">Caused by</h2><ol class="causes font-mono text-sm">"#);
        for cause in causes {
            let _ = write!(diagnostics, "<li>{}</li>", escape(&crate::error::message(cause)));
        }
        diagnostics.push_str("</ol></div>");
    }

    diagnostics
}

fn request_context(request: &Request) -> String {
    let headers: Vec<(&str, String)> = request
        .headers()
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "cookie" | "authorization" | "proxy-authorization"))
        .map(|(name, value)| (name.as_str(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let mut context = rows("Headers", &headers);

    if let Some(route) = request.current_route() {
        context.push_str(&rows(
            "Routing",
            &[("Handler", route.handler().to_owned()), ("URI", route.uri().to_owned())],
        ));
        if !route.params().is_empty() {
            let params: Vec<_> = route
                .params()
                .iter()
                .map(|(key, value)| (key.as_str(), value.clone()))
                .collect();
            context.push_str(&rows("Routing parameters", &params));
        }
    }

    context
}

/// The first frame of the backtrace in the application's own code, with the file's source.
fn application_frame(error: &Error, base_path: &Path) -> Option<(PathBuf, u32, String)> {
    let base = base_path.canonicalize().ok()?;
    // The framework's own crates are in `src` and `crates` when it's a path dependency inside the application...
    let framework: Vec<PathBuf> = ["src", "crates"]
        .iter()
        .filter_map(|directory| {
            // This crate is `crates/http` of the framework's repository...
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(directory)
                .canonicalize()
                .ok()
        })
        .collect();
    let mut trace = error.trace()?.as_ref().clone();
    trace.resolve();

    for symbol in trace.frames().iter().flat_map(backtrace::BacktraceFrame::symbols) {
        let (Some(file), Some(line)) = (symbol.filename(), symbol.lineno()) else {
            continue;
        };
        let Ok(path) = base.join(file).canonicalize() else {
            continue;
        };
        let Ok(relative) = path.strip_prefix(&base) else {
            continue;
        };
        if relative.starts_with("vendor")
            || relative.starts_with("target")
            || framework.iter().any(|framework| path.starts_with(framework))
        {
            continue;
        }
        if let Some(source) = read(&path).filter(|source| line > 0 && line as usize <= source.lines().count()) {
            return Some((relative.to_path_buf(), line, source));
        }
    }

    None
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn source_panel(title: &str, source: Option<&str>, display_path: &str, line: Option<usize>, language: &str) -> String {
    let location = line.map_or_else(|| display_path.to_owned(), |line| format!("{display_path}:{line}"));
    let mut panel = format!(
        r#"<div class="flex flex-col gap-3"><h2 class="text-lg font-semibold">{}</h2><details open class="source-panel rounded-lg border border-neutral-200 dark:border-white/10 overflow-hidden shadow-xs"><summary class="flex items-center gap-3 bg-white dark:bg-white/3 font-mono text-xs"><span class="source-dot bg-rose-500" aria-hidden="true"></span><span>{}</span></summary>"#,
        escape(title),
        escape(&location),
    );
    let source = line.zip(source);
    if let Some((line, source)) = source.filter(|(line, source)| *line > 0 && *line <= source.lines().count()) {
        let first = line.saturating_sub(5).max(1);
        let _ = write!(
            panel,
            r#"<div data-language="{}" class="source-code text-sm bg-neutral-50 border-t border-neutral-100 dark:bg-neutral-900 dark:border-white/10"><pre><code>"#,
            escape(language)
        );
        for (number, text) in source.lines().enumerate().map(|(index, text)| (index + 1, text)) {
            if number < first || number > first + 16 {
                continue;
            }
            let current = if number == line { r#" aria-current="true""# } else { "" };
            let _ = write!(
                panel,
                "<span class=\"source-line\"{current}><span class=\"line-number\">{number}</span>{}</span>",
                escape(text),
            );
        }
        panel.push_str("</code></pre></div>");
    } else {
        panel.push_str(
            r#"<p class="source-unavailable text-sm text-neutral-500 dark:text-neutral-400">Source unavailable.</p>"#,
        );
    }
    panel.push_str("</details></div>");
    panel
}

fn rows(title: &str, rows: &[(&str, String)]) -> String {
    let mut section = format!(
        r#"<div class="flex flex-col gap-3"><h2 class="text-lg font-semibold text-neutral-900 dark:text-white">{}</h2><dl>"#,
        escape(title),
    );
    for (key, value) in rows {
        let _ = write!(
            section,
            r#"<div class="context-row flex items-baseline gap-2 text-sm font-mono"><dt class="uppercase text-neutral-500 dark:text-neutral-400">{}</dt><div class="context-rule grow border-b-2 border-dotted border-neutral-300 dark:border-white/20" aria-hidden="true"></div><dd class="text-neutral-900 dark:text-white">{}</dd></div>"#,
            escape(key),
            escape(value),
        );
    }
    section.push_str("</dl></div>");
    section
}
