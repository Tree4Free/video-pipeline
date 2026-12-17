//! Live events for the dashboard via server-sent events. Each message is a rendered `<li>`.

use std::convert::Infallible;

use axum::extract::State;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use futures::Stream;
use futures::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

use crate::WebState;
use crate::error::html_escape;
use crate::present::EventLine;

pub async fn stream(
    State(state): State<WebState>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = state.bus.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|e| async move {
        let e = e.ok()?;
        let line = EventLine::new(&e);
        let video = line
            .video_id
            .map(|id| {
                format!(
                    "<a class=\"text-blue-700 hover:underline\" href=\"/videos/{id}\">#{id}</a> "
                )
            })
            .unwrap_or_default();
        let name = if e.kind.is_transient() {
            "progress"
        } else {
            "event"
        };
        let html = format!(
            "<li class=\"py-1.5 text-sm\"><span class=\"text-slate-400 tabular-nums\">{}</span> \
             {video}{}</li>",
            &line.time[11..],
            html_escape(&line.text)
        );
        Some(Ok(SseEvent::default().event(name).data(html)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}
