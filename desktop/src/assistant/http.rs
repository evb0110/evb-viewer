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
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
use super::limits::MAX_MESSAGE_BYTES;
use super::limits::{MAX_HTTP_BODY, READ_TIMEOUT};

pub const MAX_BODY: usize = MAX_HTTP_BODY;
const MAX_HEADER: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 32;
/// How long `stop` waits for the port.
const STOP_LIMIT: Duration = Duration::from_secs(2);
/// Sleep step while retrying a recently closed port.
const REBIND_STEP: Duration = Duration::from_millis(10);

/// Set once: the client went away, or the server is stopping.
#[derive(Clone, Default)]
pub struct Cancel {
    set: Arc<AtomicBool>,
    /// The server's, for a request: it ends every request at the same moment.
    server: Option<Arc<AtomicBool>>,
}

impl Cancel {
    pub fn cancel(&self) {
        self.set.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        let set = |flag: &Arc<AtomicBool>| flag.load(Ordering::SeqCst);
        set(&self.set) || self.server.as_ref().is_some_and(set)
    }

    fn of_request(server: &Self) -> Self {
        Self {
            set: Arc::default(),
            server: Some(server.set.clone()),
        }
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
    stopping: Cancel,
    connections: AtomicUsize,
    #[cfg(test)]
    listener_open: Arc<AtomicBool>,
}

#[cfg(test)]
struct ListenerOpen(Arc<AtomicBool>);

#[cfg(test)]
impl Drop for ListenerOpen {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
#[derive(Clone)]
pub struct ServerState {
    port: u16,
    shared: Arc<Shared>,
}

#[cfg(test)]
impl ServerState {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn is_serving(&self) -> bool {
        !self.shared.stopping.is_cancelled() && self.shared.listener_open.load(Ordering::SeqCst)
    }

    pub fn is_closed(&self) -> bool {
        !self.shared.listener_open.load(Ordering::SeqCst)
    }
}

pub struct Server {
    address: SocketAddr,
    shared: Arc<Shared>,
    /// Ends with the accept thread, which holds the port.
    accept: Mutex<Option<mpsc::Receiver<()>>>,
    /// So that the handler ends with the server's owner, not on the accept thread.
    _handler: Arc<dyn Handler>,
}

impl Server {
    /// Port 0 picks a free port.
    /// `handler` learns the bound port before the first request.
    pub fn bind(port: u16, handler: impl FnOnce(u16) -> Arc<dyn Handler>) -> io::Result<Self> {
        Self::bind_until(Cancel::default(), port, handler)
    }

    /// Cancelling `stopping` ends the access at once: nothing more is served, and every request in
    /// flight is cancelled. Its holder needs no `Server` for that.
    pub fn bind_until(
        stopping: Cancel,
        port: u16,
        handler: impl FnOnce(u16) -> Arc<dyn Handler>,
    ) -> io::Result<Self> {
        Self::bind_until_retrying(stopping, port, Duration::ZERO, handler)
    }

    /// Like `bind_until`, retrying `AddrInUse` on a fixed `port` for up to `retry` while
    /// `stopping` is not cancelled. Used only when this app itself just closed that port and a
    /// starting child process may still hold the old listening socket for a moment.
    pub fn bind_until_retrying(
        stopping: Cancel,
        port: u16,
        retry: Duration,
        handler: impl FnOnce(u16) -> Arc<dyn Handler>,
    ) -> io::Result<Self> {
        let listener = bind_listener(&stopping, port, retry)?;
        Self::bind_listener(stopping, listener, handler)
    }

    pub(super) fn bind_listener(
        stopping: Cancel,
        listener: TcpListener,
        handler: impl FnOnce(u16) -> Arc<dyn Handler>,
    ) -> io::Result<Self> {
        let address = listener.local_addr()?;
        let handler = handler(address.port());
        let shared = Arc::new(Shared {
            stopping,
            connections: AtomicUsize::new(0),
            #[cfg(test)]
            listener_open: Arc::new(AtomicBool::new(true)),
        });
        let (state, serves) = (shared.clone(), handler.clone());
        let (serving, accept) = mpsc::channel::<()>();
        thread::Builder::new()
            .name("evb-mcp-accept".into())
            .spawn(move || {
                let _serving = serving;
                #[cfg(test)]
                let _open = ListenerOpen(state.listener_open.clone());
                let (listener, handler) = (listener, serves);
                for stream in listener.incoming() {
                    if state.stopping.is_cancelled() {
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
            accept: Mutex::new(Some(accept)),
            _handler: handler,
        })
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn active_requests(&self) -> usize {
        self.shared.connections.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn state(&self) -> ServerState {
        ServerState {
            port: self.port(),
            shared: self.shared.clone(),
        }
    }

    #[cfg(test)]
    pub fn is_serving(&self) -> bool {
        !self.shared.stopping.is_cancelled() && self.shared.listener_open.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        !self.shared.listener_open.load(Ordering::SeqCst)
    }

    /// Ends the access and releases the port. After `STOP_LIMIT` it leaves the port to the accept
    /// thread, which serves nothing any more.
    pub fn stop(&self) {
        self.shared.stopping.cancel();
        let accept = self.accept.lock().ok().and_then(|mut a| a.take());
        let Some(accept) = accept else { return };
        let deadline = Instant::now() + STOP_LIMIT;
        while Instant::now() < deadline {
            if matches!(accept.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                return;
            }
            // Wake the accept loop so it drops the listener.
            let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(250));
            if let Err(mpsc::RecvTimeoutError::Disconnected) =
                accept.recv_timeout(Duration::from_millis(250))
            {
                return;
            }
        }
        crate::app_log::error("an MCP server did not release its port in time");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bind_listener(stopping: &Cancel, port: u16, retry: Duration) -> io::Result<TcpListener> {
    bind_listener_with(stopping, port, retry, || {})
}

fn bind_listener_with(
    stopping: &Cancel,
    port: u16,
    retry: Duration,
    mut on_wait: impl FnMut(),
) -> io::Result<TcpListener> {
    let deadline = (port != 0 && !retry.is_zero()).then(|| Instant::now() + retry);
    loop {
        if stopping.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(listener) => {
                if stopping.is_cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                return Ok(listener);
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                let Some(left) = deadline.and_then(|d| d.checked_duration_since(Instant::now()))
                else {
                    return Err(error);
                };
                if left.is_zero() {
                    return Err(error);
                }
                on_wait();
                thread::sleep(left.min(REBIND_STEP));
            }
            Err(error) => return Err(error),
        }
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
    let cancel = Cancel::of_request(&shared.stopping);
    if shared.stopping.is_cancelled() {
        return;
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
    if let Some(watcher) = watcher {
        let _ = watcher.join();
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
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline {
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
        let server = Server::bind(0, |_| Arc::new(Echo(Mutex::new(send)))).unwrap();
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
        assert!(!server.is_serving() && server.is_closed());
        let _ = held.flush();
    }

    /// Whoever started the server may not have it yet. The port is still to be released.
    #[test]
    fn the_end_of_the_access_ends_running_requests_without_the_server() {
        let (send, receive) = mpsc::channel();
        let access = Cancel::default();
        let server = Server::bind_until(access.clone(), 0, |_| Arc::new(Echo(Mutex::new(send))));
        let server = server.unwrap();
        let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut held = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        held.write_all(b"POST /wait HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        assert_eq!(next(), Wait::Started);
        // Accepted, with a request that comes after the end.
        let mut late = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        while server.active_requests() < 2 {
            thread::yield_now();
        }
        access.cancel();
        assert_eq!(next(), Wait::Cancelled(true));
        let _ = late.write_all(b"POST /wait HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(late.read(&mut [0; 8]).unwrap_or(0), 0);
        assert!(!server.is_serving());
        server.stop();
        assert!(server.is_closed());
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn foreign_port_holder_fails_immediately_without_waiting() {
        let _owner = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = _owner.local_addr().unwrap().port();
        let waited = AtomicBool::new(false);
        let error = bind_listener_with(&Cancel::default(), port, Duration::ZERO, || {
            waited.store(true, Ordering::SeqCst);
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        assert!(
            !waited.load(Ordering::SeqCst),
            "foreign holder must not enter the rebind retry wait"
        );
    }

    #[test]
    fn bind_retry_stops_promptly_when_cancelled() {
        let _owner = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = _owner.local_addr().unwrap().port();
        let access = Cancel::default();
        let worker_access = access.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = bind_listener_with(&worker_access, port, Duration::from_secs(60), || {
                let _ = entered_tx.send(());
            });
            let _ = done_tx.send(result.map(|_| ()));
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("retry loop never waited on AddrInUse");
        access.cancel();
        let error = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("cancelled bind retry did not stop promptly")
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        worker.join().unwrap();
    }

    /// Rebinding the same port right after `stop()` succeeds even while sibling threads spawn
    /// child processes that briefly inherit the old listening socket before `execve`.
    #[cfg(unix)]
    #[test]
    fn rebind_after_stop_retries_while_child_processes_spawn() {
        use std::sync::atomic::AtomicUsize;

        struct Spawners {
            stop: Arc<AtomicBool>,
            spawns: Arc<AtomicUsize>,
            threads: Vec<thread::JoinHandle<()>>,
        }
        impl Spawners {
            fn finish(mut self) -> usize {
                self.stop.store(true, Ordering::SeqCst);
                for handle in self.threads.drain(..) {
                    handle.join().expect("sibling spawner thread panicked");
                }
                self.spawns.load(Ordering::SeqCst)
            }
        }
        impl Drop for Spawners {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::SeqCst);
                for handle in self.threads.drain(..) {
                    let _ = handle.join();
                }
            }
        }

        // macOS installs `true` at `/usr/bin/true`, Linux at `/bin/true` or `/usr/bin/true`;
        // picking the existing absolute path avoids relying on PATH.
        let program = ["/usr/bin/true", "/bin/true"]
            .into_iter()
            .find(|path| std::path::Path::new(path).is_file())
            .expect("neither /usr/bin/true nor /bin/true exists");
        let stop = Arc::new(AtomicBool::new(false));
        let spawns = Arc::new(AtomicUsize::new(0));
        let threads =
            (0..8)
                .map(|_| {
                    let stop = stop.clone();
                    let spawns = spawns.clone();
                    thread::spawn(move || {
                        while !stop.load(Ordering::Relaxed) {
                            let status =
                                std::process::Command::new(program).status().unwrap_or_else(
                                    |error| panic!("sibling spawn of {program} failed: {error}"),
                                );
                            assert!(
                                status.success(),
                                "sibling spawn of {program} exited with {status}"
                            );
                            spawns.fetch_add(1, Ordering::Relaxed);
                        }
                    })
                })
                .collect();
        let spawners = Spawners {
            stop,
            spawns,
            threads,
        };

        let (send, _receive) = mpsc::channel();
        let mut server = Server::bind(0, |_| Arc::new(Echo(Mutex::new(send.clone())))).unwrap();
        let port = server.port();
        for round in 0..50 {
            server.stop();
            let send = send.clone();
            server = Server::bind_until_retrying(
                Cancel::default(),
                port,
                Duration::from_secs(1),
                move |_| Arc::new(Echo(Mutex::new(send))),
            )
            .unwrap_or_else(|error| panic!("rebind failed on round {round}: {error}"));
            assert_eq!(server.port(), port);
        }
        server.stop();
        assert!(
            spawners.finish() > 0,
            "sibling threads must spawn child processes during the rebind loop"
        );
    }
}
