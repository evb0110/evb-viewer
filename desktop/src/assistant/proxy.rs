//! The legacy stdio registration (section 12.1). Electron wrote client
//! configurations that run the app executable with `ELECTRON_RUN_AS_NODE=1`
//! and one argument, `…/resources/app.asar/scripts/evb-mcp-proxy.mjs`, plus
//! `EVB_MCP_URL` and `EVB_MCP_TOKEN`. When the native executable replaces the
//! old one at that path, exactly that invocation runs this proxy: a port of
//! `evb-mcp-proxy.mjs` that relays newline-delimited or Content-Length framed
//! JSON-RPC from stdin to the loopback server. The script path is matched as
//! text and never opened, so the executable is no script runner, and it
//! forwards only to a loopback address.
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use super::limits::{MAX_MESSAGE_BYTES as MAX_MESSAGE, TOOL_CALL_TIMEOUT as TIMEOUT};
use crate::worker;

/// Starts the stdio-to-loopback MCP proxy without Electron's
/// `ELECTRON_RUN_AS_NODE=1` or `app.asar` path. The updater knows both forms.
pub use evb_updater::mcp_proxy::NATIVE_ARG;
use evb_updater::mcp_proxy::is_legacy_script;

const DEFAULT_PORT: &str = "38672";
const MAX_BATCH: usize = 32;

/// Recognizes either the native `evb-viewer-next --mcp-proxy` invocation or
/// Electron's legacy `ELECTRON_RUN_AS_NODE=1 .../app.asar/scripts/evb-mcp-proxy.mjs`
/// registration so upgrades keep working.
pub fn recognized(args: &[OsString], run_as_node: Option<&OsStr>) -> bool {
    if let [arg] = args
        && arg == OsStr::new(NATIVE_ARG)
    {
        return true;
    }
    if run_as_node != Some(OsStr::new("1")) {
        return false;
    }
    matches!(args, [script] if is_legacy_script(script))
}

fn target(env: &dyn Fn(&str) -> Option<String>) -> Result<SocketAddr, String> {
    let url = env("EVB_MCP_URL")
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            let host = env("EVB_MCP_HOST")
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty());
            let port = env("EVB_MCP_PORT")
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty());
            format!(
                "http://{}:{}",
                host.as_deref().unwrap_or("127.0.0.1"),
                port.as_deref().unwrap_or(DEFAULT_PORT)
            )
        });
    let parsed = url::Url::parse(&url).map_err(|e| format!("{url}: {e}"))?;
    let loopback = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if parsed.scheme() != "http" || !loopback {
        return Err(format!(
            "{url}: only a loopback http:// EVB Viewer endpoint is supported"
        ));
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let host = parsed
        .host_str()
        .unwrap_or("127.0.0.1")
        .trim_matches(['[', ']']);
    (host, port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .find(|a| a.ip().is_loopback())
        .ok_or_else(|| format!("{url}: no loopback address"))
}

struct Flight {
    cancelled: bool,
    stream: Option<TcpStream>,
}

type Flights = Arc<Mutex<HashMap<String, Arc<Mutex<Flight>>>>>;

struct Proxy {
    address: Result<SocketAddr, String>,
    url: String,
    token: String,
    flights: Flights,
    out: Arc<Mutex<Box<dyn Write + Send>>>,
}

fn id_key(id: &serde_json::Value) -> Option<String> {
    match id {
        serde_json::Value::String(_) | serde_json::Value::Number(_) => Some(id.to_string()),
        _ => None,
    }
}

impl Proxy {
    fn write(&self, message: &[u8]) {
        let mut out = self.out.lock().unwrap();
        let _ = out.write_all(message);
        if message.last() != Some(&b'\n') {
            let _ = out.write_all(b"\n");
        }
        let _ = out.flush();
    }

    fn unavailable(&self, id: serde_json::Value, detail: &str) -> serde_json::Value {
        serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603,
            "message": format!("EVB Viewer MCP endpoint is unavailable at {}: {detail}", self.url)}})
    }

    fn forward(&self, body: &[u8], flight: &Arc<Mutex<Flight>>) -> Result<Vec<u8>, String> {
        let address = self.address.clone()?;
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(10))
            .map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(TIMEOUT))
            .map_err(|e| e.to_string())?;
        {
            let mut flight = flight.lock().unwrap();
            if flight.cancelled {
                return Err("Request cancelled by MCP client.".into());
            }
            flight.stream = stream.try_clone().ok();
        }
        let mut head = format!(
            "POST / HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if !self.token.is_empty() {
            head.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        head.push_str("Connection: close\r\n\r\n");
        stream
            .write_all(head.as_bytes())
            .map_err(|e| e.to_string())?;
        stream.write_all(body).map_err(|e| e.to_string())?;
        let missing_reply = |error: io::Error| {
            format!("Result unknown: {error}. Check the document before retrying.")
        };
        let mut reader = BufReader::new(stream);
        let mut status = 0u16;
        let mut length = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).map_err(missing_reply)? == 0 {
                return Err("Result unknown: connection closed before a reply. Check the document before retrying.".into());
            }
            let line = line.trim_end();
            if line.is_empty() {
                if status == 100 {
                    status = 0;
                    continue;
                }
                break;
            }
            if let Some(rest) = line
                .strip_prefix("HTTP/1.1 ")
                .or_else(|| line.strip_prefix("HTTP/1.0 "))
            {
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
        let mut response = Vec::new();
        match length {
            Some(n) if n <= MAX_MESSAGE => {
                response.resize(n, 0);
                reader.read_exact(&mut response).map_err(missing_reply)?;
            }
            Some(_) => return Err("response too large".into()),
            None => {
                reader
                    .take(MAX_MESSAGE as u64)
                    .read_to_end(&mut response)
                    .map_err(missing_reply)?;
            }
        }
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let parsed: Option<serde_json::Value> = serde_json::from_slice(&response).ok();
        let is_rpc = |v: &serde_json::Value| {
            v["jsonrpc"] == "2.0" && (v.get("result").is_some() || v.get("error").is_some())
        };
        if let Some(value) = &parsed
            && (is_rpc(value)
                || value
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && a.iter().all(is_rpc)))
        {
            return Ok(response);
        }
        let detail = parsed
            .as_ref()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&response).trim().to_owned());
        Err(format!(
            "HTTP {status}: {}",
            if detail.is_empty() {
                "HTTP error".into()
            } else {
                detail
            }
        ))
    }

    fn track(&self, ids: &[serde_json::Value]) -> Arc<Mutex<Flight>> {
        let flight = Arc::new(Mutex::new(Flight {
            cancelled: false,
            stream: None,
        }));
        let mut flights = self.flights.lock().unwrap();
        for key in ids.iter().filter_map(id_key) {
            flights.insert(key, flight.clone());
        }
        flight
    }

    fn release(&self, flight: &Arc<Mutex<Flight>>) {
        self.flights
            .lock()
            .unwrap()
            .retain(|_, f| !Arc::ptr_eq(f, flight));
    }

    fn cancel_listed(&self, parsed: &serde_json::Value) {
        let items: Vec<&serde_json::Value> = match parsed {
            serde_json::Value::Array(items) => items.iter().collect(),
            single => vec![single],
        };
        for item in items {
            if item["method"] == "notifications/cancelled"
                && let Some(key) = id_key(&item["params"]["requestId"])
                && let Some(flight) = self.flights.lock().unwrap().remove(&key)
            {
                let mut flight = flight.lock().unwrap();
                flight.cancelled = true;
                // Closing the connection cancels the request on the server.
                if let Some(stream) = flight.stream.take() {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
        }
    }

    fn ids(parsed: Option<&serde_json::Value>) -> Vec<serde_json::Value> {
        let Some(parsed) = parsed else {
            return vec![serde_json::Value::Null];
        };
        let items: Vec<&serde_json::Value> = match parsed {
            serde_json::Value::Array(items) => items.iter().collect(),
            single => vec![single],
        };
        items
            .into_iter()
            .filter_map(|item| {
                let id = item.as_object()?.get("id")?;
                Some(match id {
                    serde_json::Value::String(_) | serde_json::Value::Number(_) => id.clone(),
                    _ => serde_json::Value::Null,
                })
            })
            .collect()
    }

    fn dispatch_one(&self, body: Vec<u8>, ids: Vec<serde_json::Value>) -> Option<Vec<u8>> {
        let flight = self.track(&ids);
        let outcome = self.forward(&body, &flight);
        let cancelled = flight.lock().unwrap().cancelled;
        self.release(&flight);
        match outcome {
            Ok(response) if !cancelled && !response.is_empty() => Some(response),
            Ok(_) => None,
            Err(_) if cancelled => None,
            Err(detail) => {
                let lines: Vec<String> = ids
                    .into_iter()
                    .map(|id| self.unavailable(id, &detail).to_string())
                    .collect();
                Some(lines.join("\n").into_bytes())
            }
        }
    }

    fn dispatch(&self, message: Vec<u8>) {
        let parsed: Option<serde_json::Value> = serde_json::from_slice(&message).ok();
        if let Some(parsed) = &parsed {
            self.cancel_listed(parsed);
        }
        if let Some(serde_json::Value::Array(items)) = &parsed
            && !items.is_empty()
            && items.len() <= MAX_BATCH
        {
            let responses: Vec<serde_json::Value> = worker::each("evb-proxy-item", items, |item| {
                if item.is_array() {
                    return Some(serde_json::json!({"jsonrpc": "2.0", "id": null,
                                "error": {"code": -32600, "message": "Invalid Request"}}));
                }
                let ids = Self::ids(Some(item));
                let id = ids.first().cloned();
                let flight = self.track(&ids);
                let outcome = self.forward(item.to_string().as_bytes(), &flight);
                let cancelled = flight.lock().unwrap().cancelled;
                self.release(&flight);
                match outcome {
                    _ if cancelled => None,
                    Ok(body) if body.is_empty() => None,
                    Ok(body) => serde_json::from_slice(&body).ok(),
                    Err(detail) => id.map(|id| self.unavailable(id, &detail)),
                }
            })
            .into_iter()
            .filter_map(|response| response.ok().flatten())
            .collect();
            if !responses.is_empty() {
                self.write(serde_json::Value::Array(responses).to_string().as_bytes());
            }
            return;
        }
        let ids = Self::ids(parsed.as_ref());
        if let Some(response) = self.dispatch_one(message, ids) {
            self.write(&response);
        }
    }
}

enum Frame {
    Message(Vec<u8>),
    Bad(String),
}

fn content_length_header(line: &[u8]) -> Option<Option<usize>> {
    let colon = line.iter().position(|&b| b == b':')?;
    let name = std::str::from_utf8(&line[..colon]).ok()?.trim();
    if !name.eq_ignore_ascii_case("content-length") {
        return None;
    }
    let value = std::str::from_utf8(&line[colon + 1..]).ok()?.trim();
    Some(value.parse::<usize>().ok())
}

/// Reads one message: a `Content-Length` framed body, or one line.
fn next_frame(input: &mut impl BufRead) -> io::Result<Option<Frame>> {
    let mut first = Vec::new();
    if input
        .by_ref()
        .take(MAX_MESSAGE as u64)
        .read_until(b'\n', &mut first)?
        == 0
    {
        return Ok(None);
    }
    while matches!(first.last(), Some(b'\n' | b'\r')) {
        first.pop();
    }
    let Some(mut length) = content_length_header(&first) else {
        return Ok(Some(Frame::Message(first)));
    };
    loop {
        let mut line = Vec::new();
        if input
            .by_ref()
            .take(MAX_MESSAGE as u64)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(None);
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if line.is_empty() {
            break;
        }
        if let Some(parsed) = content_length_header(&line) {
            length = parsed;
        }
    }
    let Some(length) = length.filter(|n| *n <= MAX_MESSAGE) else {
        return Ok(Some(Frame::Bad(
            "MCP stdio message is missing Content-Length header.".into(),
        )));
    };
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(Frame::Message(body)))
}

pub fn serve(
    input: impl Read,
    output: Box<dyn Write + Send>,
    env: &dyn Fn(&str) -> Option<String>,
) -> i32 {
    let address = target(env);
    let url = env("EVB_MCP_URL")
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| match &address {
            Ok(address) => format!("http://{address}"),
            Err(_) => "the configured address".into(),
        });
    let proxy = Arc::new(Proxy {
        address,
        url,
        token: env("EVB_MCP_TOKEN")
            .map(|t| t.trim().to_owned())
            .unwrap_or_default(),
        flights: Arc::default(),
        out: Arc::new(Mutex::new(output)),
    });
    let mut input = BufReader::new(input);
    let (done, finished) = mpsc::channel::<()>();
    let mut workers = 0usize;
    loop {
        match next_frame(&mut input) {
            Ok(Some(Frame::Message(message))) if message.is_empty() => {}
            Ok(Some(Frame::Message(message))) => {
                let proxy = proxy.clone();
                let done = done.clone();
                workers += 1;
                // Without a thread the frame is answered here, before the next one is read.
                worker::run("evb-proxy-request", move |_| {
                    proxy.dispatch(message);
                    let _ = done.send(());
                });
            }
            Ok(Some(Frame::Bad(message))) => proxy.write(
                serde_json::json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": message}})
                    .to_string()
                    .as_bytes(),
            ),
            Ok(None) | Err(_) => break,
        }
    }
    // Stdin closed: finish what is in flight, as Node's event loop does.
    for _ in 0..workers {
        let _ = finished.recv();
    }
    0
}

/// The process entry for a recognized legacy invocation.
pub fn main() -> i32 {
    serve(io::stdin(), Box::new(io::stdout()), &|name| {
        std::env::var(name).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_and_exact_legacy_invocations_are_recognized() {
        let one = |s: &str| vec![OsString::from(s)];
        let on = Some(OsStr::new("1"));
        // Native invocation works without ELECTRON_RUN_AS_NODE or app.asar.
        assert!(recognized(&one(NATIVE_ARG), None));
        assert!(recognized(&one(NATIVE_ARG), on));
        assert!(!recognized(
            &[OsString::from(NATIVE_ARG), OsString::from("--extra")],
            None
        ));
        let unix = "/opt/EVB Viewer/resources/app.asar/scripts/evb-mcp-proxy.mjs";
        let windows = r"C:\Program Files\EVB Viewer\resources\app.asar\scripts\evb-mcp-proxy.mjs";
        let mac =
            "/Applications/EVB Viewer.app/Contents/Resources/app.asar/scripts/evb-mcp-proxy.mjs";
        for path in [unix, windows, mac] {
            assert!(recognized(&one(path), on), "{path}");
        }
        // Near misses fall through to the normal launch.
        assert!(!recognized(&one(unix), None));
        assert!(!recognized(&one(unix), Some(OsStr::new("0"))));
        assert!(!recognized(&one(unix), Some(OsStr::new("true"))));
        assert!(!recognized(
            &[OsString::from(unix), OsString::from("--url")],
            on
        ));
        assert!(!recognized(&[], on));
        assert!(!recognized(&one("/tmp/evil.mjs"), on));
        assert!(!recognized(&one("/opt/app/scripts/evb-mcp-proxy.mjs"), on));
        assert!(!recognized(
            &one("/opt/xapp.asar/scripts/evb-mcp-proxy.mjs"),
            on
        ));
        assert!(!recognized(&one(&format!("{unix}.js")), on));
        assert!(!recognized(
            &one("/opt/app.asar/scripts/evb-pi-mcp-extension.mjs"),
            on
        ));
        assert!(!recognized(&one("/books/a.pdf"), on));
    }

    #[test]
    fn only_loopback_http_targets_are_forwarded() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(target(&env(&[])).unwrap().port(), 38672);
        assert_eq!(
            target(&env(&[("EVB_MCP_URL", "http://127.0.0.1:38671")]))
                .unwrap()
                .port(),
            38671
        );
        assert!(target(&env(&[("EVB_MCP_URL", "http://localhost:4000")])).is_ok());
        assert!(target(&env(&[("EVB_MCP_URL", "http://[::1]:4000")])).is_ok());
        assert!(target(&env(&[("EVB_MCP_URL", "https://127.0.0.1:4000")])).is_err());
        assert!(target(&env(&[("EVB_MCP_URL", "http://example.com:38671")])).is_err());
        assert!(target(&env(&[("EVB_MCP_URL", "http://10.0.0.1:38671")])).is_err());
    }

    #[test]
    fn losing_a_reply_after_dispatch_is_not_a_failed_or_repeated_operation() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (finish, release) = mpsc::channel();
        let edits = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let document = edits.clone();
        let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"edit"}}"#;
        let peer = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut header = String::new();
            loop {
                header.clear();
                assert_ne!(reader.read_line(&mut header).unwrap(), 0);
                if header == "\r\n" {
                    break;
                }
            }
            let mut submitted = vec![0; body.len()];
            reader.read_exact(&mut submitted).unwrap();
            assert_eq!(submitted, body);
            drop(reader);
            release.recv().unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            document.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let proxy = Proxy {
            address: Ok(address),
            token: String::new(),
            url: format!("http://{address}"),
            flights: Arc::default(),
            out: Arc::new(Mutex::new(Box::new(Vec::<u8>::new()))),
        };
        let reply = proxy.dispatch_one(body.to_vec(), vec![1.into()]).unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(edits.load(std::sync::atomic::Ordering::SeqCst), 0);
        finish.send(()).unwrap();
        peer.join().unwrap();
        assert_eq!(edits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Result unknown"),
            "{reply}"
        );
    }

    #[test]
    fn frames_lines_and_content_length() {
        struct Chunked<'a> {
            bytes: &'a [u8],
            step: usize,
        }
        impl Read for Chunked<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.bytes.len().min(buf.len()).min(self.step);
                buf[..n].copy_from_slice(&self.bytes[..n]);
                self.bytes = &self.bytes[n..];
                Ok(n)
            }
        }
        let wire = b"{\"a\":1}\r\nContent-Length: 7\r\n\r\n{\"b\":2}Content-Length: x\r\n\r\n";
        for step in [1, 2, 7, 14, 15, wire.len()] {
            let mut input = BufReader::new(Chunked { bytes: wire, step });
            assert!(
                matches!(next_frame(&mut input).unwrap(), Some(Frame::Message(m)) if m == b"{\"a\":1}"),
                "step={step}"
            );
            assert!(
                matches!(next_frame(&mut input).unwrap(), Some(Frame::Message(m)) if m == b"{\"b\":2}"),
                "step={step}"
            );
            assert!(
                matches!(next_frame(&mut input).unwrap(), Some(Frame::Bad(_))),
                "step={step}"
            );
            assert!(next_frame(&mut input).unwrap().is_none(), "step={step}");
        }
    }

    #[test]
    fn refused_threads_leave_every_frame_answered() {
        #[derive(Clone, Default)]
        struct Out(Arc<Mutex<Vec<u8>>>);
        impl Write for Out {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            "\n",
            r#"[{"jsonrpc":"2.0","id":2,"method":"a"},{"jsonrpc":"2.0","id":3,"method":"b"}]"#,
            "\n",
        );
        let out = Out::default();
        // Nothing listens on port 1, so each request gets the ordinary "not reachable" answer.
        let env = |name: &str| (name == "EVB_MCP_URL").then(|| "http://127.0.0.1:1".to_owned());
        let output = Box::new(out.clone());
        let code = worker::refusal::during(|| serve(input.as_bytes(), output, &env));
        assert_eq!(code, 0);
        let written = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let replies: Vec<serde_json::Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 2, "{written}");
        assert_eq!(replies[0]["id"], 1);
        assert!(replies[0]["error"].is_object());
        assert_eq!(
            (&replies[1][0]["id"], &replies[1][1]["id"]),
            (&2.into(), &3.into())
        );
    }
}
