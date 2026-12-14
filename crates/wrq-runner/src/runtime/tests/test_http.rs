//! Lightweight Tokio + Hyper HTTP/1.1 mock server for unit and integration tests.
//!
//! Runs natively on `wrq_runner::io_runtime()` over TCP or Unix sockets, delivering
//! incoming requests over an `mpsc` channel so tests can assert method, URL, headers,
//! and body and send deterministic HTTP responses directly over Tokio/Hyper.

use std::{
    io::{self, Cursor},
    net::{SocketAddr, TcpListener as StdTcpListener},
    path::Path,
    pin::Pin,
    sync::{mpsc, Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::{
    body::{Bytes, Frame, Incoming},
    header::{HeaderName, HeaderValue},
    service::service_fn,
    Response as HyperResponse,
};
use hyper_util::rt::TokioIo;
use tokio::{
    net::{TcpListener, UnixListener},
    sync::oneshot,
};

/// Type aliases for ergonomic test-server drop-in usage.
pub type Server = TestHttpServer;
/// Type alias for [`TestResponse`].
pub type Response = TestResponse;
/// Type alias for [`TestRequest`].
pub type Request = TestRequest;

/// A header name/value pair on a test request or response.
#[derive(Clone, Debug)]
pub struct Header {
    /// Header name.
    pub field: HeaderField,
    /// Header value.
    pub value: HeaderVal,
}

/// Wrapper for header field name with case-insensitive `.equiv()` comparison.
#[derive(Clone, Debug)]
pub struct HeaderField(String);

impl HeaderField {
    /// Case-insensitive comparison against an ASCII header name.
    #[must_use]
    pub fn equiv(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }

    /// Raw header name string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Wrapper for header value string.
#[derive(Clone, Debug)]
pub struct HeaderVal(String);

impl HeaderVal {
    /// Raw header value string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Header {
    /// Builds a header from byte slices.
    pub fn from_bytes(name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<Self, ()> {
        let name = std::str::from_utf8(name.as_ref())
            .map_err(|_| ())?
            .to_owned();
        let value = std::str::from_utf8(value.as_ref())
            .map_err(|_| ())?
            .to_owned();
        Ok(Self {
            field: HeaderField(name),
            value: HeaderVal(value),
        })
    }
}

/// HTTP method enum for test assertions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    /// `GET`
    Get,
    /// `HEAD`
    Head,
    /// `POST`
    Post,
    /// `PUT`
    Put,
    /// `PATCH`
    Patch,
    /// `DELETE`
    Delete,
    /// `OPTIONS`
    Options,
    /// Any other HTTP method.
    Other(String),
}

impl Method {
    fn from_hyper(method: &hyper::Method) -> Self {
        match method.as_str() {
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            "PATCH" => Self::Patch,
            "DELETE" => Self::Delete,
            "OPTIONS" => Self::Options,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Uppercase HTTP method string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Options => "OPTIONS",
            Self::Other(s) => s.as_str(),
        }
    }
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Numeric HTTP status code wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusCode(pub u16);

impl From<u16> for StatusCode {
    fn from(code: u16) -> Self {
        Self(code)
    }
}

enum TestResponseBody {
    Full(Vec<u8>),
    Stream(tokio::sync::mpsc::UnboundedReceiver<Bytes>),
}

/// A mock HTTP response returned by a test handler.
pub struct TestResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: TestResponseBody,
}

impl TestResponse {
    /// Creates a `200 OK` response from a UTF-8 string.
    #[must_use]
    pub fn from_string(text: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: TestResponseBody::Full(text.into().into_bytes()),
        }
    }

    /// Creates a `200 OK` response from raw bytes.
    #[must_use]
    pub fn from_data(data: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: TestResponseBody::Full(data.into()),
        }
    }

    /// Creates an empty response with the given status code.
    #[must_use]
    pub fn empty(status: impl Into<StatusCode>) -> Self {
        Self {
            status: status.into().0,
            headers: Vec::new(),
            body: TestResponseBody::Full(Vec::new()),
        }
    }

    /// Creates a chunked streaming response backed by an unbounded channel.
    #[must_use]
    pub fn streaming(
        status: impl Into<StatusCode>,
    ) -> (Self, tokio::sync::mpsc::UnboundedSender<Bytes>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                status: status.into().0,
                headers: Vec::new(),
                body: TestResponseBody::Stream(rx),
            },
            tx,
        )
    }

    /// Overrides the HTTP status code.
    #[must_use]
    pub fn with_status_code(mut self, status: impl Into<StatusCode>) -> Self {
        self.status = status.into().0;
        self
    }

    /// Appends a response header.
    #[must_use]
    pub fn with_header(mut self, header: Header) -> Self {
        self.headers.push((header.field.0, header.value.0));
        self
    }

    /// Appends a response header in place.
    pub fn add_header(&mut self, header: Header) {
        self.headers.push((header.field.0, header.value.0));
    }

    fn into_hyper(self) -> HyperResponse<UnsyncBoxBody<Bytes, std::convert::Infallible>> {
        let mut builder = HyperResponse::builder().status(self.status);
        for (name, value) in self.headers {
            if let (Ok(n), Ok(v)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(&value),
            ) {
                builder = builder.header(n, v);
            }
        }
        let body = match self.body {
            TestResponseBody::Full(bytes) => Full::new(Bytes::from(bytes)).boxed_unsync(),
            TestResponseBody::Stream(rx) => UnboundedBytesBody(rx).boxed_unsync(),
        };
        builder.body(body).expect("valid test response")
    }
}

struct UnboundedBytesBody(tokio::sync::mpsc::UnboundedReceiver<Bytes>);

impl hyper::body::Body for UnboundedBytesBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|opt| opt.map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// An incoming HTTP request captured by [`TestHttpServer`].
pub struct TestRequest {
    method: Method,
    url: String,
    headers: Vec<Header>,
    body: Cursor<Vec<u8>>,
    reply: Option<oneshot::Sender<TestResponse>>,
}

impl TestRequest {
    /// Request HTTP method.
    #[must_use]
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// Request path and query string.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Request headers.
    #[must_use]
    pub fn headers(&self) -> &[Header] {
        &self.headers
    }

    /// Readable handle over the buffered request body.
    pub fn as_reader(&mut self) -> &mut dyn io::Read {
        &mut self.body
    }

    /// Sends the mock response back to the client.
    pub fn respond(mut self, response: TestResponse) -> io::Result<()> {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(response);
        }
        Ok(())
    }
}

/// A local Tokio + Hyper HTTP/1.1 test server.
pub struct TestHttpServer {
    addr: String,
    rx: Mutex<mpsc::Receiver<TestRequest>>,
    stop: Option<oneshot::Sender<()>>,
}

impl TestHttpServer {
    /// Binds a TCP test server on `addr` (e.g. `"127.0.0.1:0"`).
    pub fn http(addr: &str) -> io::Result<Self> {
        let listener = StdTcpListener::bind(addr)?;
        Self::from_listener(listener)
    }

    /// Wraps an already-bound `std::net::TcpListener`.
    pub fn from_listener(listener: StdTcpListener) -> io::Result<Self> {
        let addr = listener.local_addr()?.to_string();
        listener.set_nonblocking(true)?;
        let runtime = crate::io_runtime();
        let tcp = {
            let _guard = runtime.enter();
            TcpListener::from_std(listener)?
        };
        let (tx, rx) = mpsc::channel();
        let (stop, mut stopped) = oneshot::channel();
        let tx = Arc::new(tx);
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = tcp.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let tx = Arc::clone(&tx);
                        tokio::spawn(async move {
                            serve_io(TokioIo::new(stream), tx).await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            rx: Mutex::new(rx),
            stop: Some(stop),
        })
    }

    /// Binds a Unix-domain socket test server at `path`.
    pub fn http_unix(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let addr = path.display().to_string();
        let runtime = crate::io_runtime();
        let listener = {
            let _guard = runtime.enter();
            UnixListener::bind(path)?
        };
        let (tx, rx) = mpsc::channel();
        let (stop, mut stopped) = oneshot::channel();
        let tx = Arc::new(tx);
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let tx = Arc::clone(&tx);
                        tokio::spawn(async move {
                            serve_io(TokioIo::new(stream), tx).await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            rx: Mutex::new(rx),
            stop: Some(stop),
        })
    }

    /// Bound address string (`host:port` for TCP, path for Unix socket).
    #[must_use]
    pub fn server_addr(&self) -> ServerAddr {
        ServerAddr(self.addr.clone())
    }

    /// Blocks until the next request arrives.
    pub fn recv(&self) -> io::Result<TestRequest> {
        self.rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "test server closed"))
    }

    /// Returns a pending request without blocking, or `Ok(None)` if none is queued.
    pub fn try_recv(&self) -> io::Result<Option<TestRequest>> {
        match self
            .rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_recv()
        {
            Ok(req) => Ok(Some(req)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "test server closed",
            )),
        }
    }

    /// Waits up to `timeout` for the next request.
    pub fn recv_timeout(&self, timeout: Duration) -> io::Result<Option<TestRequest>> {
        match self
            .rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv_timeout(timeout)
        {
            Ok(req) => Ok(Some(req)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "test server closed",
            )),
        }
    }

    /// Iterator over incoming requests until the server stops.
    pub fn incoming_requests(&self) -> impl Iterator<Item = TestRequest> + '_ {
        std::iter::from_fn(|| self.recv().ok())
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.stop.take();
    }
}

/// Bound address wrapper with `.to_ip()` and `Display`.
#[derive(Clone, Debug)]
pub struct ServerAddr(String);

impl ServerAddr {
    /// Parses the bound address as a `SocketAddr`.
    #[must_use]
    pub fn to_ip(&self) -> Option<SocketAddr> {
        self.0.parse().ok()
    }
}

impl std::fmt::Display for ServerAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

async fn serve_io<I>(io: TokioIo<I>, tx: Arc<mpsc::Sender<TestRequest>>)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let svc = service_fn(move |req: hyper::Request<Incoming>| {
        let tx = Arc::clone(&tx);
        async move {
            let method = Method::from_hyper(req.method());
            let url = req.uri().to_string();
            let headers = req
                .headers()
                .iter()
                .map(|(k, v)| Header {
                    field: HeaderField(k.as_str().to_owned()),
                    value: HeaderVal(v.to_str().unwrap_or_default().to_owned()),
                })
                .collect();
            let body = req
                .into_body()
                .collect()
                .await
                .map(|c| c.to_bytes().to_vec())
                .unwrap_or_default();
            let (reply_tx, reply_rx) = oneshot::channel();
            let test_req = TestRequest {
                method,
                url,
                headers,
                body: Cursor::new(body),
                reply: Some(reply_tx),
            };
            let _ = tx.send(test_req);
            let resp = reply_rx.await.unwrap_or_else(|_| TestResponse::empty(500));
            Ok::<_, std::convert::Infallible>(resp.into_hyper())
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(io, svc)
        .await;
}
