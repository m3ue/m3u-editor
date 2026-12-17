use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::{Html, ViewFile, ViewFinder};
use crate::config::Config;
use crate::error::Result;
use crate::session::Session;

/// Renders the templates with one file extension, such as `MiniJinja`'s `.html`.
///
/// Register an engine for its extension with [`ViewConfig::engine`](super::ViewConfig::engine).
/// Views with that extension then render through it:
///
/// ```
/// use laravel::view::{Engine, Html, Template, ViewConfig};
/// # fn markdown_to_html(markdown: &str) -> String { markdown.to_owned() }
///
/// /// Renders Markdown views, such as `resources/views/about.md`.
/// struct Markdown;
///
/// impl Engine for Markdown {
///     fn render(&self, template: &Template<'_>) -> laravel::Result<Html> {
///         let markdown = template.source()?;
///         Ok(Html::raw(markdown_to_html(&markdown)))
///     }
/// }
///
/// fn views(views: &mut ViewConfig) {
///     views.engine("md", Markdown);
/// }
/// ```
///
/// Engines read templates with [`Template::source`] and [`ViewFile::contents`], never from their
/// path, because a package's views are embedded in the binary.
///
/// The framework keeps one engine per registration. An engine may serve several applications,
/// such as in tests, so it should key anything it caches by the application's [`ViewFinder`].
/// In debug mode, which [`Template::debug`] reports, edited templates should show on the next
/// render without a restart.
///
/// Errors in a template should be [`TemplateError`]s, so that the debug page shows the file and
/// line. Engines should offer templates the framework's helpers in their own syntax:
/// [`vite`](super::vite),
/// [`vite_react_refresh`](super::vite_react_refresh), [`js`](super::js),
/// [`url::to`](crate::url::to),
/// [`url::vendor_asset`](crate::url::vendor_asset),
/// [`session::csrf_token`](crate::session::csrf_token),
/// [`csrf_field`](crate::session::csrf_field), the session's values from
/// [`Template::session`], and [`Attributes`](super::Attributes) for
/// components' attributes.
pub trait Engine: Send + Sync + 'static {
    /// Renders the template, or only its [block](Template::block) when one is requested. An
    /// engine without blocks should fail when a block is requested.
    ///
    /// # Errors
    ///
    /// Fails when the template can't be read, isn't valid, or fails to render. The response is
    /// a `500`.
    fn render(&self, template: &Template<'_>) -> Result<Html>;
}

impl<E: Engine + ?Sized> Engine for Arc<E> {
    fn render(&self, template: &Template<'_>) -> Result<Html> {
        (**self).render(template)
    }
}

/// The output format of a render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// HTML, with values escaped.
    Html,
    /// Plain text, such as a hand-written text body, with values displayed unescaped.
    PlainText,
    /// HTML for an email's generated text body. Values are escaped as HTML and the mail
    /// components use simple markup, and the email then converts the result to text.
    TextVersion,
}

/// A view for an [`Engine`] to render: its file, its data, and the application's views.
pub struct Template<'a> {
    pub(super) name: &'a str,
    pub(super) file: &'a ViewFile,
    pub(super) shared: &'a Map<String, Value>,
    pub(super) request: &'a Map<String, Value>,
    pub(super) data: &'a Map<String, Value>,
    pub(super) markup: &'a [(String, Html)],
    #[cfg(feature = "minijinja")]
    pub(super) values: &'a [(String, minijinja::Value)],
    pub(super) old_input: Option<&'a Map<String, Value>>,
    pub(super) block: Option<&'a str>,
    pub(super) format: Format,
    pub(super) finder: &'a Arc<ViewFinder>,
    pub(super) session: Option<&'a Session>,
    pub(super) config: &'a Config,
    #[cfg(feature = "minijinja")]
    pub(super) minijinja: &'a [super::jinja::Configure],
}

impl Template<'_> {
    /// The view's name, as it was given, such as `users.index`.
    #[must_use]
    pub const fn name(&self) -> &str {
        self.name
    }

    /// The template's file, or the path it was embedded from, for messages. Read the template
    /// with [`source`](Self::source).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.file.path
    }

    /// The template's source. It is read from the template's file, or from the binary when the
    /// template is embedded, as a package's views are.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read, or isn't UTF-8.
    pub fn source(&self) -> Result<Cow<'static, str>> {
        Ok(self.file.contents()?)
    }

    /// The extension that the file was found by, which chose this engine.
    #[must_use]
    pub fn extension(&self) -> &str {
        &self.file.extension
    }

    /// A copy of the view's data merged over the shared data, for engines that take one map.
    /// Engines that can layer maps should use [`data_layers`](Self::data_layers) instead.
    ///
    /// The map also holds the markup given with [`View::with_html`](super::View::with_html) as
    /// strings. An engine that escapes values must display those strings unescaped.
    #[must_use]
    pub fn data(&self) -> Map<String, Value> {
        let mut data = self.shared.clone();
        for layer in [self.request, self.data] {
            data.extend(layer.iter().map(|(key, value)| (key.clone(), value.clone())));
        }
        for (name, markup) in self.markup {
            data.insert(name.clone(), Value::String(markup.as_str().to_owned()));
        }
        data
    }

    /// The view's data in its three layers, plus its markup. Each layer replaces the ones
    /// before it where names collide.
    #[must_use]
    pub const fn data_layers(&self) -> DataLayers<'_> {
        DataLayers {
            shared: self.shared,
            request: self.request,
            view: self.data,
            markup: self.markup,
        }
    }

    /// The block to render instead of the whole template, as with
    /// [`View::fragment`](super::View::fragment), or `None` to render the whole template.
    #[must_use]
    pub const fn block(&self) -> Option<&str> {
        self.block
    }

    /// Whether the view renders plain text, such as an email's text body. In that case, an
    /// engine that escapes HTML must display values unescaped.
    #[must_use]
    pub const fn is_plain_text(&self) -> bool {
        matches!(self.format, Format::PlainText)
    }

    #[cfg(feature = "minijinja")]
    pub(crate) const fn format(&self) -> Format {
        self.format
    }

    /// The finder for the templates that this template refers to, such as its layout.
    #[must_use]
    pub const fn finder(&self) -> &Arc<ViewFinder> {
        self.finder
    }

    /// The request's session, for template helpers such as `session(..)`. Returns `None` on
    /// routes that don't start a session. Routes in the `web` group start one.
    #[must_use]
    pub const fn session(&self) -> Option<&Session> {
        self.session
    }

    /// The old input attached directly to this view with [`View::with_input`](super::View::with_input),
    /// if any, for template helpers such as `old(..)`.
    #[must_use]
    pub const fn old_input(&self) -> Option<&Map<String, Value>> {
        self.old_input
    }

    /// Whether the application is in debug mode. In debug mode, engines should read templates
    /// again on every render.
    #[must_use]
    pub const fn debug(&self) -> bool {
        self.config.app.debug
    }

    /// The application's configuration.
    #[must_use]
    pub const fn config(&self) -> &Config {
        self.config
    }
}

/// Formats the template without its data, session, and configuration, which may hold secrets.
impl fmt::Debug for Template<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Template")
            .field("name", &self.name)
            .field("file", &self.file)
            .field("block", &self.block)
            .finish_non_exhaustive()
    }
}

/// A view's data in layers, as [`Template::data_layers`] returns it.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DataLayers<'a> {
    /// The data the application shares with every view.
    pub shared: &'a Map<String, Value>,
    /// The data shared with the views of this request.
    pub request: &'a Map<String, Value>,
    /// The view's own data.
    pub view: &'a Map<String, Value>,
    /// Markup to display unescaped. It replaces data with the same names in every layer above.
    pub markup: &'a [(String, Html)],
}

/// An error in a template, at a file and line. Engines return these errors so that the debug page
/// can show the template's source around the line.
#[derive(Debug)]
pub struct TemplateError {
    message: String,
    path: PathBuf,
    line: Option<usize>,
    contents: Option<Cow<'static, str>>,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl TemplateError {
    /// Creates an error with `message` in the template at `path`, with no line yet.
    pub fn new(message: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            message: message.into(),
            path: path.into(),
            line: None,
            contents: None,
            source: None,
        }
    }

    /// Sets the error's line, counting from one.
    #[must_use]
    pub const fn line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }

    /// Sets the template's source, as [`Template::source`] or [`ViewFile::contents`] read it, for
    /// the debug page to show around the line. Without it, the page reads the template's path,
    /// which may not exist on disk for an embedded view.
    #[must_use]
    pub fn contents(mut self, contents: impl Into<Cow<'static, str>>) -> Self {
        self.contents = Some(contents.into());
        self
    }

    /// Sets the error that caused this one.
    #[must_use]
    pub fn caused_by(mut self, source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// The template's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The line, counting from one, or `None` when the line is unknown.
    #[must_use]
    pub const fn line_number(&self) -> Option<usize> {
        self.line
    }

    pub(crate) fn file_contents(&self) -> Option<&str> {
        self.contents.as_deref()
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}", self.message, self.path.display())?;
        if let Some(line) = self.line {
            write!(f, ":{line}")?;
        }
        f.write_str(")")
    }
}

impl std::error::Error for TemplateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}
