//! Isolated HTTPS. Every server has its own key, CA, ephemeral port and routes.
//! No OS trust store, proxy, external network, profile or installer is involved.
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};

#[derive(Clone)]
pub struct Response {
    pub status: u16,
    headers: String,
    declared_len: Option<usize>,
    stalled: bool,
    pause: Duration,
    late_pause: Option<(usize, Duration)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        let len = body.len();
        Self {
            status: 200,
            headers: String::new(),
            declared_len: Some(len),
            stalled: false,
            pause: Duration::ZERO,
            late_pause: None,
            body,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::ok([])
        }
    }

    /// Announces one more byte than it sends and waits for the client to leave.
    #[allow(dead_code)] // Only the app's tests cancel a transfer.
    pub fn stalled(mut self) -> Self {
        if let Some(len) = &mut self.declared_len {
            *len += 1;
        }
        self.stalled = true;
        self
    }

    /// Omits Content-Length so the end of the body is only the close of the stream.
    #[allow(dead_code)] // Only the updater's own tests omit Content-Length.
    pub fn without_content_length(mut self) -> Self {
        self.declared_len = None;
        self
    }

    /// Announces the whole body, sends `len` bytes and waits for the client to leave.
    #[allow(dead_code)] // Only the updater's own tests let a download fall silent.
    pub fn silent_after(mut self, len: usize) -> Self {
        self.body.truncate(len);
        self.stalled = true;
        self
    }

    /// Waits before every four bytes of the body.
    #[allow(dead_code)] // As above.
    pub fn slowly(mut self, pause: Duration) -> Self {
        self.pause = pause;
        self
    }

    /// Waits `pause` before every four bytes once `after` bytes have been sent.
    #[allow(dead_code)] // Only the updater's own tests slow a transfer mid-stream.
    pub fn then_slowly(mut self, after: usize, pause: Duration) -> Self {
        self.late_pause = Some((after, pause));
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push_str(&format!("{name}: {value}\r\n"));
        self
    }
}

#[derive(Default)]
struct State {
    routes: HashMap<String, Response>,
    first: HashMap<String, VecDeque<Response>>,
    requests: Vec<(String, String)>,
}

pub struct Server {
    pub origin: String,
    pub ca: Vec<u8>,
    address: SocketAddr,
    state: Arc<Mutex<State>>,
    stopping: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Server {
    pub fn new() -> Self {
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap().der().to_vec();
        let issuer = Issuer::new(params, key);
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let tls = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut server = Self {
            origin: format!("https://{address}"),
            ca,
            address,
            state: Arc::default(),
            stopping: Arc::default(),
            handle: None,
        };
        let state = server.state.clone();
        let stopping = server.stopping.clone();
        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            for stream in listener.incoming() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                let stream = stream.unwrap();
                let state = state.clone();
                let tls = tls.clone();
                let stopping = stopping.clone();
                workers.push(thread::spawn(move || {
                    handle_connection(stream, &state, &tls, &stopping);
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        server.handle = Some(handle);
        server
    }

    pub fn set(&self, path: &str, response: Response) {
        self.state
            .lock()
            .unwrap()
            .routes
            .insert(path.to_owned(), response);
    }

    /// Answers the next requests with these, one each, before the set response.
    #[allow(dead_code)] // As `silent_after`.
    pub fn first(&self, path: &str, responses: impl IntoIterator<Item = Response>) {
        self.state
            .lock()
            .unwrap()
            .first
            .insert(path.to_owned(), responses.into_iter().collect());
    }

    pub fn redirect(&self, path: &str, status: u16, destination: &str) {
        self.set(
            path,
            Response::status(status).header("Location", &format!("{}{destination}", self.origin)),
        );
    }

    pub fn requests(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().requests.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(2));
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

fn handle_connection(
    stream: TcpStream,
    state: &Mutex<State>,
    tls: &Arc<ServerConfig>,
    stopping: &AtomicBool,
) {
    let timeout = Some(Duration::from_secs(5));
    // macOS refuses a limit once the client is gone.
    if (stream.set_read_timeout(timeout))
        .and_then(|()| stream.set_write_timeout(timeout))
        .is_err()
    {
        return;
    }
    let mut tls = StreamOwned::new(ServerConnection::new(tls.clone()).unwrap(), stream);
    let mut lines = BufReader::new(&mut tls).lines();
    // The unknown-CA test fails the handshake before sending a request.
    let Some(Ok(first)) = lines.next() else {
        return;
    };
    let path = first.split_whitespace().nth(1).unwrap();
    let headers = lines
        .map(Result::unwrap)
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let reply = {
        let mut state = state.lock().unwrap();
        state.requests.push((path.to_owned(), headers));
        // Stable returns the common release for all targets. Keep the original
        // request above so tests can assert the exact wire format.
        let path = match path.split_once('?') {
            Some(("/landing/api/releases/latest", _)) => "/landing/api/releases/latest",
            _ => path,
        };
        state
            .first
            .get_mut(path)
            .and_then(VecDeque::pop_front)
            .or_else(|| state.routes.get(path).cloned())
            .unwrap_or_else(|| Response::status(404))
    };
    let length = reply
        .declared_len
        .map_or_else(String::new, |len| format!("Content-Length: {len}\r\n"));
    let head = format!(
        "HTTP/1.1 {} Test\r\n{}{length}Connection: close\r\n\r\n",
        reply.status, reply.headers
    );
    // A client refusing length or status may close immediately.
    let _ = tls.write_all(head.as_bytes()).and_then(|()| {
        if reply.pause.is_zero() && reply.late_pause.is_none() {
            tls.write_all(&reply.body)?;
        } else {
            let mut sent = 0_usize;
            for part in reply.body.chunks(4) {
                tls.flush()?;
                let pause = match reply.late_pause {
                    Some((after, late)) if sent >= after => late,
                    _ => reply.pause,
                };
                if !pause.is_zero() {
                    let deadline = Instant::now() + pause;
                    while !stopping.load(Ordering::Acquire) {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        thread::sleep(left.min(Duration::from_millis(50)));
                    }
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                }
                tls.write_all(part)?;
                sent += part.len();
            }
        }
        tls.flush()
    });
    if reply.stalled {
        let deadline = Instant::now() + Duration::from_secs(30);
        let poll = Some(Duration::from_millis(100));
        // Without a limit it must not wait.
        if tls.sock.set_read_timeout(poll).is_ok() {
            while !stopping.load(Ordering::Acquire) && Instant::now() < deadline {
                match tls.read(&mut [0]) {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) => {}
                    _ => break,
                }
            }
        }
    }
}
