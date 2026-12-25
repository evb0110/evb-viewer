//! A small HTTP/1.1 server bound to 127.0.0.1, enough for JSON-RPC over POST
//! as `createHttpHandler.ts` serves it: one request per connection, a 16 KiB
//! header and a 1 MiB body limit, no chunked bodies. A request is cancelled
//! when its client disconnects or the server stops, which ends its reply wait.
//! An admitted document operation has its own lifetime.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

#[cfg(test)]
use super::limits::MAX_MESSAGE_BYTES;
use super::limits::{MAX_HTTP_BODY, READ_TIMEOUT};

pub const MAX_BODY: usize = MAX_HTTP_BODY;
const MAX_HEADER: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 32;

/// Set once: the client went away, or the server is stopping.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct Request {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub struct Response {
    pub status: u16,
    /// JSON, or nothing for 202.
    pub body: Option<Vec<u8>>,
}

impl Response {
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        Self {
            status,
            body: Some(serde_json::to_vec(value).unwrap_or_default()),
        }
    }

    pub fn accepted() -> Self {
        Self {
            status: 202,
            body: None,
        }
    }
}

pub trait Handler: Send + Sync + 'static {
    fn handle(&self, request: Request, cancel: &Cancel) -> Response;
}

struct Shared {
    stopping: AtomicBool,
    connections: AtomicUsize,
    active: Mutex<Vec<Cancel>>,
}

pub struct Server {
    address: SocketAddr,
    shared: Arc<Shared>,
    accept: Option<thread::JoinHandle<()>>,
}

impl Server {
    /// Port 0 picks a free port.
    /// `handler` learns the bound port before the first request.
    pub fn bind(port: u16, handler: impl FnOnce(u16) -> Arc<dyn Handler>) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let address = listener.local_addr()?;
        let handler = handler(address.port());
        let shared = Arc::new(Shared {
            stopping: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
            active: Mutex::new(Vec::new()),
        });
        let state = shared.clone();
        let accept = thread::Builder::new()
            .name("evb-mcp-accept".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if state.stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    if state.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        state.connections.fetch_sub(1, Ordering::SeqCst);
                        let _ = respond(&stream, &busy());
                        continue;
                    }
                    let state = state.clone();
                    let handler = handler.clone();
                    let spawned = thread::Builder::new()
                        .name("evb-mcp-request".into())
                        .spawn({
                            let state = state.clone();
                            move || {
                                serve(stream, &*handler, &state);
                                state.connections.fetch_sub(1, Ordering::SeqCst);
                            }
                        });
                    if spawned.is_err() {
                        state.connections.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?;
        Ok(Self {
            address,
            shared,
            accept: Some(accept),
        })
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn active_requests(&self) -> usize {
        self.shared.connections.load(Ordering::Relaxed)
    }

    /// Stops accepting, cancels every request in flight and releases the port.
    pub fn stop(&mut self) {
        if self.shared.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        for cancel in self
            .shared
            .active
            .lock()
            .map(|a| a.clone())
            .unwrap_or_default()
        {
            cancel.cancel();
        }
        // Wake the accept loop so it drops the listener.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(250));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn busy() -> Response {
    Response::json(
        503,
        &serde_json::json!({"error": "Too many MCP connections."}),
    )
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Service Unavailable",
    }
}

fn respond(mut stream: &TcpStream, response: &Response) -> io::Result<()> {
    let body = response.body.as_deref().unwrap_or_default();
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n",
        response.status,
        reason(response.status),
        body.len()
    );
    if response.body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn error(status: u16, message: &str) -> Response {
    Response::json(status, &serde_json::json!({ "error": message }))
}

enum Parsed {
    Request(Request),
    Refused(Response),
}

fn parse(reader: &mut BufReader<&TcpStream>, stream: &TcpStream) -> io::Result<Parsed> {
    let mut head = Vec::new();
    loop {
        let before = head.len();
        let read = reader
            .by_ref()
            .take((MAX_HEADER + 1 - before.min(MAX_HEADER)) as u64)
            .read_until(b'\n', &mut head)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if head.len() > MAX_HEADER {
            return Ok(Parsed::Refused(error(
                431,
                "Request headers are too large.",
            )));
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.lines();
    let mut start = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(path)) = (start.next(), start.next()) else {
        return Ok(Parsed::Refused(error(400, "Malformed HTTP request.")));
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let mut request = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body: Vec::new(),
    };
    if request.header("transfer-encoding").is_some() {
        return Ok(Parsed::Refused(error(
            411,
            "Chunked MCP requests are not supported.",
        )));
    }
    let length = match request.header("content-length") {
        None => 0,
        Some(value) => match value.parse::<usize>() {
            Ok(length) => length,
            Err(_) => return Ok(Parsed::Refused(error(400, "Malformed Content-Length."))),
        },
    };
    if length > MAX_BODY {
        return Ok(Parsed::Refused(Response::json(
            413,
            &super::mcp::error_response(
                serde_json::Value::Null,
                -32700,
                "JSON-RPC request body is too large.",
            ),
        )));
    }
    if length > 0
        && request
            .header("expect")
            .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let mut writer = stream;
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    request.body = vec![0; length];
    reader.read_exact(&mut request.body)?;
    Ok(Parsed::Request(request))
}

fn serve(stream: TcpStream, handler: &dyn Handler, shared: &Shared) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(&stream);
    let request = match parse(&mut reader, &stream) {
        Ok(Parsed::Request(request)) => request,
        Ok(Parsed::Refused(response)) => {
            let _ = respond(&stream, &response);
            return;
        }
        Err(_) => return,
    };
    let cancel = Cancel::default();
    if let Ok(mut active) = shared.active.lock() {
        active.push(cancel.clone());
    }
    if shared.stopping.load(Ordering::SeqCst) {
        cancel.cancel();
    }
    // A client that closes its end cancels the request it sent.
    // Without a thread for this, the request simply runs to its end.
    let watcher = stream.try_clone().ok().and_then(|watch| {
        let cancel = cancel.clone();
        crate::worker::builder("evb-mcp-watch")
            .spawn(move || {
                let _ = watch.set_read_timeout(None);
                let mut probe = [0u8; 1];
                if matches!(watch.peek(&mut probe), Ok(0) | Err(_)) {
                    cancel.cancel();
                }
            })
            .ok()
    });
    let response = handler.handle(request, &cancel);
    if !cancel.is_cancelled() {
        let _ = respond(&stream, &response);
    }
    let _ = stream.shutdown(Shutdown::Both);
    if let Ok(mut active) = shared.active.lock() {
        active.retain(|c| !Arc::ptr_eq(&c.0, &cancel.0));
    }
    if let Some(watcher) = watcher {
        let _ = watcher.join();
    }
}

/// Darwin can finish a TCP handshake while a concurrent posix_spawn still
/// holds the listening socket. Probe the stopped server with one real request.
/// Even one response byte counts as serving. A timeout is a test failure.
#[cfg(test)]
pub fn serves_http(port: u16) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionRefused, ConnectionReset};

    fn probe(port: u16) -> io::Result<bool> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
        Ok(stream.read(&mut [0])? != 0)
    }

    // Bound the entire exchange. On Darwin, setting a socket timeout after
    // the peer has already reset the connection can itself fail with EINVAL.
    let (send, receive) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(probe(port));
    });
    match receive
        .recv_timeout(Duration::from_secs(5))
        .expect("HTTP probe did not finish")
    {
        Ok(served) => served,
        Err(e)
            if matches!(
                e.kind(),
                ConnectionRefused | ConnectionReset | ConnectionAborted | BrokenPipe
            ) =>
        {
            false
        }
        Err(e) => panic!("could not check the listener on port {port}: {e}"),
    }
}

/// A blocking loopback client for the checks.
#[cfg(test)]
pub fn post(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    let mut stream =
        TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    read_response(stream)
}

#[cfg(test)]
pub fn get(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    let mut stream =
        TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    let mut head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    read_response(stream)
}

#[cfg(test)]
fn read_response(stream: TcpStream) -> io::Result<(u16, Vec<u8>)> {
    let mut reader = BufReader::new(stream);
    let mut status = 0;
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let line = line.trim_end();
        if line.is_empty() {
            if status == 100 {
                status = 0;
                continue;
            }
            break;
        }
        if let Some(rest) = line.strip_prefix("HTTP/1.1 ") {
            status = rest
                .split(' ')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = Vec::new();
    match length {
        Some(length) if length <= MAX_MESSAGE_BYTES => {
            body.resize(length, 0);
            reader.read_exact(&mut body)?;
        }
        Some(_) => return Err(io::Error::other("response too large")),
        None => {
            reader
                .take(MAX_MESSAGE_BYTES as u64)
                .read_to_end(&mut body)?;
        }
    }
    Ok((status, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// What a `/wait` request reports: it reached the handler, then whether
    /// it saw its cancellation within 5 s.
    #[derive(Debug, PartialEq)]
    enum Wait {
        Started,
        Cancelled(bool),
    }

    struct Echo(Mutex<mpsc::Sender<Wait>>);

    impl Handler for Echo {
        fn handle(&self, request: Request, cancel: &Cancel) -> Response {
            if request.path == "/wait" {
                let _ = self.0.lock().unwrap().send(Wait::Started);
                for _ in 0..500 {
                    if cancel.is_cancelled() {
                        let _ = self.0.lock().unwrap().send(Wait::Cancelled(true));
                        return Response::accepted();
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                let _ = self.0.lock().unwrap().send(Wait::Cancelled(false));
            }
            Response {
                status: 200,
                body: Some(request.body),
            }
        }
    }

    #[test]
    fn serves_bounded_bodies_and_cancels_on_disconnect_and_stop() {
        let (send, receive) = mpsc::channel();
        let mut server = Server::bind(0, |_| Arc::new(Echo(Mutex::new(send)))).unwrap();
        let port = server.port();
        let (status, body) = post(port, "/", &[], b"{\"a\":1}", Duration::from_secs(5)).unwrap();
        assert_eq!((status, body.as_slice()), (200, &b"{\"a\":1}"[..]));
        let (status, _) = post(
            port,
            "/",
            &[("Expect", "100-continue")],
            &[b'x'; 2048],
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(status, 200);

        // Payloads larger than the old 1 MiB cap (e.g. large bookmark batches) succeed.
        let large_payload = vec![b'b'; 2 * 1024 * 1024];
        let (status, echoed) =
            post(port, "/", &[], &large_payload, Duration::from_secs(5)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(echoed.len(), large_payload.len());

        let mut big = TcpStream::connect(("127.0.0.1", port)).unwrap();
        big.write_all(
            format!(
                "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                MAX_BODY + 1
            )
            .as_bytes(),
        )
        .unwrap();
        let (status, body) = read_response(big).unwrap();
        assert_eq!(status, 413);
        assert!(String::from_utf8_lossy(&body).contains("too large"));

        // The client hangs up while its request runs.
        let mut gone = TcpStream::connect(("127.0.0.1", port)).unwrap();
        gone.write_all(b"POST /wait HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next(), Wait::Started);
        drop(gone);
        assert_eq!(next(), Wait::Cancelled(true));

        // The server stops while a request runs. Stop only once this request
        // is in the handler: a connection still queued when the server stops
        // is closed unserved, and in-flight counts can still include the
        // previous request, which reports before it deregisters.
        let mut held = TcpStream::connect(("127.0.0.1", port)).unwrap();
        held.write_all(b"POST /wait HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        assert_eq!(next(), Wait::Started);
        server.stop();
        assert_eq!(next(), Wait::Cancelled(true));
        assert!(!serves_http(port));
        let _ = held.flush();
    }
}
