//! Server-sent events, for pushing updates to a page as they happen, such as tasks added by
//! other users or a job's progress.
//!
//! An [`EventStream`] is a response that sends [`Event`]s over one long-lived connection. The
//! browser reads them with its `EventSource` API or the `@laravel/stream` hooks. To learn more,
//! check out the responses guide's section on
//! [event streams](https://github.com/laravel/rust-framework/blob/0.x/docs/responses.md#event-streams).

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::response::sse::{self, KeepAlive, Sse};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream, Stream, StreamExt};
use http::HeaderValue;
use jiff::ZonedDateTimeArithmetic;
use tokio::sync::mpsc;

use super::html::Html;
use super::response_headers::PendingHeaders;
use super::streamed::{channel, report, spawn_producer};
use crate::context::{Context, Internals};
use crate::error::{Error, Result};
use crate::http::{ClientGone, IntoResponse, Response};

/// A stream of server-sent events, sent as a response.
///
/// ```no_run
/// use laravel::http::sse::{Event, EventStream};
/// use laravel::stream::{self, Stream, StreamExt};
/// use laravel::view::{data, view};
///
/// # fn added_tasks() -> impl Stream<Item = String> + Send + 'static { stream::empty() }
/// async fn stream() -> EventStream {
///     EventStream::new(added_tasks().map(|task| {
///         Event::new("task-added", view("tasks.index", data! { task }).fragment("row"))
///     }))
/// }
/// ```
///
/// Data sent without a name becomes an `update` event. The stream ends with an `update` event
/// whose data is `</stream>`, which the `@laravel/stream` hooks listen for:
///
/// ```no_run
/// use laravel::http::Json;
/// use laravel::http::sse::EventStream;
/// use laravel::stream::{self, StreamExt};
///
/// async fn progress() -> EventStream {
///     // Sends `update` events of `{"done":1}`, `{"done":2}`, and `{"done":3}`...
///     let events = stream::iter(1..=3).map(|done| Json(serde_json::json!({ "done": done })));
///
///     EventStream::new(events)
/// }
/// ```
///
/// Each view renders as its event is sent. When a view fails to render, or JSON can't be
/// serialized, Laravel reports the error and skips the event. By then the response has already
/// begun, so it can't become an error page.
///
/// On a quiet stream, the response sends a comment every 15 seconds so proxies don't close the
/// connection. The stream ends when the server begins to shut down, so it doesn't hold up a
/// deploy. In that case, the stream ends without its end event, so browsers reconnect to the new
/// server.
#[must_use = "an event stream does nothing unless it's returned as a response"]
pub struct EventStream {
    events: BoxStream<'static, ChannelItem>,
    producer: Option<BoxFuture<'static, ()>>,
    keep_alive: Duration,
    end: Option<Event>,
    headers: PendingHeaders,
}

enum ChannelItem {
    Event(Event),
    Failed,
}

impl EventStream {
    super::response_headers::header_methods!(headers);

    /// Send the stream's events. Each item is an [`Event`], or data for an `update` event.
    pub fn new<E>(events: impl Stream<Item = E> + Send + 'static) -> Self
    where
        E: Into<Event> + 'static,
    {
        Self::with_events(events.map(|event| ChannelItem::Event(event.into())).boxed(), None)
    }

    /// Send each event a producer sends, as soon as it sends it. The producer runs as its own task
    /// in the request's context, so helpers such as `view()` work inside it and errors propagate
    /// with `?`. The task starts when Laravel builds the response from this value.
    ///
    /// Once the client disconnects, Laravel drops the producer at its current `.await`, and
    /// [`Sender::send`] fails with [`ClientGone`] without reporting an error. For work that must
    /// finish or clean up asynchronously after a client leaves, move the [`Sender`] into
    /// [`laravel::task::background`](crate::task::background) and watch [`Sender::closed`]. When
    /// the producer returns any other error, or panics, Laravel [reports](crate::errors) it and
    /// ends the stream early without sending the end event.
    ///
    /// ```no_run
    /// use laravel::http::sse::{Event, EventStream};
    ///
    /// async fn progress() -> EventStream {
    ///     EventStream::channel(async |sse| {
    ///         sse.send("Starting").await?;
    ///         sse.send(Event::new("done", "Finished")).await?;
    ///         Ok(())
    ///     })
    /// }
    /// ```
    pub fn channel<F, Fut>(produce: F) -> Self
    where
        F: FnOnce(Sender) -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let (producer, events) = channel(|sender| produce(Sender(sender)), ChannelItem::Failed);

        Self::with_events(events, Some(producer))
    }

    fn with_events(events: BoxStream<'static, ChannelItem>, producer: Option<BoxFuture<'static, ()>>) -> Self {
        Self {
            events,
            producer,
            keep_alive: Duration::from_secs(15),
            end: Some(Event::from("</stream>")),
            headers: PendingHeaders::default(),
        }
    }

    /// End the stream with this event, instead of an `update` event of `</stream>`.
    pub fn end_with(mut self, event: impl Into<Event>) -> Self {
        self.end = Some(event.into());
        self
    }

    /// End the stream without an end event.
    pub fn without_end_event(mut self) -> Self {
        self.end = None;
        self
    }

    /// Send a comment at this interval on a quiet stream, such as `30.seconds()`, so proxies
    /// don't close the connection. The default is every 15 seconds.
    pub fn keep_alive(mut self, every: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.keep_alive = crate::clock::exact_duration(every);
        self
    }
}

/// Sends an [`EventStream::channel`] response's events.
#[derive(Debug, Clone)]
pub struct Sender(mpsc::Sender<ChannelItem>);

impl Sender {
    /// Send an [`Event`], or data for an `update` event. When 16 earlier events are still waiting
    /// for the client, `send` waits until one of them is sent.
    ///
    /// # Errors
    ///
    /// Fails with [`ClientGone`], a `499`, once the client disconnects. [`EventStream::channel`]
    /// drops its producer task on disconnect and doesn't report [`ClientGone`].
    pub async fn send(&self, event: impl Into<Event>) -> Result<()> {
        self.0
            .send(ChannelItem::Event(event.into()))
            .await
            .map_err(|_| Error::new(499, ClientGone))
    }

    /// Wait until the client disconnects and the response stops reading events.
    ///
    /// Inside [`EventStream::channel`]'s own closure, Laravel already drops the producer on
    /// disconnect. Use `closed` when you move the `Sender` into another task, such as
    /// [`laravel::task::background`](crate::task::background), that must stop waiting on upstream
    /// work when the client leaves and still run async cleanup afterward.
    pub async fn closed(&self) {
        self.0.closed().await;
    }
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EventStream")
            .field("keep_alive", &self.keep_alive)
            .finish_non_exhaustive()
    }
}

impl IntoResponse for EventStream {
    fn into_response(self) -> Response {
        if let Some(producer) = self.producer {
            spawn_producer(producer);
        }

        let events = stream::unfold(Some((self.events, self.end)), |state| async move {
            let (mut events, end) = state?;
            match events.next().await {
                Some(ChannelItem::Event(event)) => Some((event, Some((events, end)))),
                Some(ChannelItem::Failed) => None,
                None => end.map(|event| (event, None)),
            }
        })
        .filter_map(|event| std::future::ready(event.sse().map_err(report).ok()))
        .map(Ok::<_, Infallible>);
        let events = match Context::current() {
            Some(context) => events.take_until(context.shutdown()).boxed(),
            None => events.boxed(),
        };

        let mut response = Sse::new(events)
            .keep_alive(KeepAlive::new().interval(self.keep_alive))
            .into_response();
        response
            .headers_mut()
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
        self.headers.finish(response)
    }
}

/// One server-sent event. It holds data, usually with a name that the page listens for.
#[derive(Debug, Clone)]
#[must_use = "an event does nothing unless it's sent in an event stream"]
pub struct Event {
    name: Option<String>,
    data: EventData,
    id: Option<String>,
}

impl Event {
    /// An event with a name, which the page listens for with `EventSource::addEventListener`.
    /// When the name contains a line break, Laravel reports the error and skips the event.
    pub fn new(name: impl Into<String>, data: impl Into<EventData>) -> Self {
        Self {
            name: Some(name.into()),
            data: data.into(),
            id: None,
        }
    }

    /// An event without a name, which browsers call `message`. Data sent on its own, rather than
    /// as an `Event`, becomes an `update` event instead.
    pub fn message(data: impl Into<EventData>) -> Self {
        Self {
            name: None,
            data: data.into(),
            id: None,
        }
    }

    /// Give the event an ID. A browser that reconnects sends the last ID it received in the
    /// `Last-Event-ID` header, so the stream can resume after that event. When the ID contains a
    /// line break, Laravel reports the error and skips the event.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    fn sse(self) -> crate::Result<sse::Event> {
        let fields = [("name", self.name.as_deref()), ("ID", self.id.as_deref())];
        for (field, value) in fields {
            if let Some(value) = value
                && value.contains(['\n', '\r', '\0'])
            {
                return Err(crate::error::fail(format!(
                    "an event's {field} can't contain line breaks: `{value}`"
                )));
            }
        }

        let mut data = match self.data.0 {
            Data::Text(text) => text,
            Data::Html(html) => html.into_string(),
            Data::Rendered(source) => source.render()?,
            Data::Json(json) => json.map_err(|error| crate::error::fail(error))?,
        };
        // Axum splits at both CR and LF, so normalize CRLF to avoid adding blank data lines...
        if data.contains("\r\n") {
            data = data.replace("\r\n", "\n");
        }
        // Browsers drop events without data, but a single line break still triggers their listeners...
        if data.is_empty() {
            data.push('\n');
        }

        let mut event = sse::Event::default();
        if let Some(name) = self.name {
            event = event.event(name);
        }
        event = event.data(data);
        if let Some(id) = self.id {
            event = event.id(id);
        }
        Ok(event)
    }
}

/// Data on its own becomes an `update` event.
impl<D: Into<EventData>> From<D> for Event {
    fn from(data: D) -> Self {
        Self::new("update", data)
    }
}

/// An event's data: text, `Html`, a view, or JSON wrapped in [`Json`](crate::http::Json). A view
/// renders as its event is sent.
#[derive(Debug, Clone)]
pub struct EventData(Data);

impl EventData {
    /// Data that's rendered as the event is sent, such as a view.
    pub(crate) fn rendered(source: impl Render) -> Self {
        Self(Data::Rendered(Arc::new(source)))
    }
}

/// An event's data that's rendered as the event is sent.
pub(crate) trait Render: std::fmt::Debug + Send + Sync + 'static {
    /// The data, or why it can't be rendered.
    fn render(&self) -> crate::Result<String>;
}

#[derive(Debug, Clone)]
enum Data {
    Text(String),
    Html(Html),
    Rendered(Arc<dyn Render>),
    Json(Result<String, String>),
}

impl<T: serde::Serialize> From<crate::http::Json<T>> for EventData {
    fn from(crate::http::Json(value): crate::http::Json<T>) -> Self {
        Self(Data::Json(serde_json::to_string(&value).map_err(|error| {
            format!("an event's JSON can't be serialized: {error}")
        })))
    }
}

impl From<String> for EventData {
    fn from(text: String) -> Self {
        Self(Data::Text(text))
    }
}

impl From<&str> for EventData {
    fn from(text: &str) -> Self {
        Self(Data::Text(text.to_owned()))
    }
}

impl From<Html> for EventData {
    fn from(html: Html) -> Self {
        Self(Data::Html(html))
    }
}
