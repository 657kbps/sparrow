//! Deadline policy at Rig's HTTP boundary. Provider encoding and SSE framing
//! remain in Rig; even bytes that produce no content event reset the idle wait.
use super::Timeouts;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use rig_core::http_client::{
    BoxedStream, Error, HttpClientExt, LazyBody, MultipartForm, Request, Response, Result,
    StreamingResponse,
};
use std::{future::Future, time::Duration};

/// `HttpClientExt` fixes its own `Error` as the trait's error type, and that
/// type alone is at least 128 bytes. A `Result` carrying it by value makes every
/// request, streamed chunk and deadline check move that much. The helpers box it
/// and each trait method unpacks it once, at the boundary Rig dictates.
type Boxed<T> = std::result::Result<T, Box<Error>>;

/// Local timeout diagnostic, classified separately from upstream error replies.
#[derive(Debug)]
pub(super) struct DeadlineExceeded(&'static str);
impl std::fmt::Display for DeadlineExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for DeadlineExceeded {}

#[derive(Clone)]
pub(super) struct TimedClient {
    inner: rig_reqwest::ReqwestClient,
    timeouts: Timeouts,
}
impl TimedClient {
    pub(super) fn new(client: reqwest::Client, timeouts: Timeouts) -> Self {
        Self {
            inner: client.into(),
            timeouts,
        }
    }
}

async fn with_deadline<T>(
    deadline: Option<Duration>,
    operation: impl Future<Output = Result<T>>,
    message: &'static str,
) -> Boxed<T> {
    match deadline {
        Some(deadline) => tokio::time::timeout(deadline, operation)
            .await
            .map_err(|_| Box::new(Error::instance(DeadlineExceeded(message))))?
            .map_err(Box::new),
        None => operation.await.map_err(Box::new),
    }
}

// The model service uses streaming. Keep the trait's unary/multipart entry
// points bounded too, without buffering their lazy response bodies here.
async fn unary<U: Send + 'static>(
    operation: impl Future<Output = Result<Response<LazyBody<U>>>>,
    timeouts: Timeouts,
) -> Boxed<Response<LazyBody<U>>> {
    let response = with_deadline(
        Some(timeouts.response),
        operation,
        "Model response headers timed out",
    )
    .await?;
    Ok(response.map(|body| {
        // Rig reads this body lazily and expects its own error type back, so the
        // deadline travelled with the body is unpacked here, once per body.
        Box::pin(async move {
            with_deadline(timeouts.idle, body, "Model response body timed out")
                .await
                .map_err(|error| *error)
        }) as LazyBody<U>
    }))
}

impl HttpClientExt for TimedClient {
    fn send<T, U>(
        &self,
        request: Request<T>,
    ) -> impl Future<Output = Result<Response<LazyBody<U>>>> + Send + 'static
    where
        T: Into<Bytes> + Send,
        U: From<Bytes> + Send + 'static,
    {
        // Rig's trait fixes the error type it takes back: the helper boxes it to
        // keep the awaited `Result` small on every request, and it returns here.
        let response = unary(self.inner.send(request), self.timeouts);
        async move { response.await.map_err(|error| *error) }
    }

    fn send_multipart<U>(
        &self,
        request: Request<MultipartForm>,
    ) -> impl Future<Output = Result<Response<LazyBody<U>>>> + Send + 'static
    where
        U: From<Bytes> + Send + 'static,
    {
        let response = unary(self.inner.send_multipart(request), self.timeouts);
        async move { response.await.map_err(|error| *error) }
    }

    async fn send_streaming<T>(&self, request: Request<T>) -> Result<StreamingResponse>
    where
        T: Into<Bytes> + Send,
    {
        let response = with_deadline(
            Some(self.timeouts.response),
            self.inner.send_streaming(request),
            "Model response headers timed out",
        )
        .await
        .map_err(|error| *error)?;
        let idle = self.timeouts.idle;
        Ok(response.map(|body| {
            let chunks = stream::unfold((body, false), move |(mut body, ended)| async move {
                if ended {
                    return None;
                }
                // Wait for the transport chunk, not a parsed SSE/content event.
                // Surface a timeout once, then stop reading the abandoned body.
                match with_deadline(
                    idle,
                    async { body.next().await.transpose() },
                    "Model stream idle timeout",
                )
                .await
                .map_err(|error| *error)
                {
                    Ok(Some(chunk)) => Some((Ok(chunk), (body, false))),
                    Ok(None) => None,
                    Err(error) => Some((Err(error), (body, true))),
                }
            });
            Box::pin(chunks) as BoxedStream
        }))
    }
}
