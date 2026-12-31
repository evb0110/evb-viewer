//! HTTPS to pinned endpoints only. The agent never follows redirects itself:
//! each route names the single hop it accepts, and every read is bounded.

use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a download may go without a single byte. A slow one that still
/// moves has no limit unless another source exists for this download.
#[cfg(not(feature = "fixture"))]
const DOWNLOAD_SILENCE: Duration = Duration::from_secs(30);
#[cfg(feature = "fixture")]
const DOWNLOAD_SILENCE: Duration = Duration::from_secs(2);
/// How long a download must run before its rate can trigger a second source.
#[cfg(not(feature = "fixture"))]
const SLOW_AFTER: Duration = Duration::from_secs(60);
#[cfg(feature = "fixture")]
const SLOW_AFTER: Duration = Duration::from_millis(500);
/// Remaining time above which a slow download tries its second source.
#[cfg(not(feature = "fixture"))]
const SLOW_REMAINING: Duration = Duration::from_secs(30 * 60);
#[cfg(feature = "fixture")]
const SLOW_REMAINING: Duration = Duration::from_millis(1500);
/// How long the second source is measured before deciding whether it is faster.
#[cfg(not(feature = "fixture"))]
const MIRROR_PROBE: Duration = Duration::from_secs(15);
#[cfg(feature = "fixture")]
const MIRROR_PROBE: Duration = Duration::from_millis(400);
/// The waits before each new try of a download that broke off. They start
/// again whenever a try gets further than all before it.
#[cfg(not(feature = "fixture"))]
const DOWNLOAD_PAUSES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
#[cfg(feature = "fixture")]
const DOWNLOAD_PAUSES: [Duration; 3] = [Duration::from_millis(50); 3];
/// How soon a wait between two tries notices a cancellation.
const CANCEL_POLL: Duration = Duration::from_millis(100);
const USER_AGENT: &str = concat!("EVB-Viewer-Next-Updater/", env!("CARGO_PKG_VERSION"));

/// The pinned endpoint set.
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    /// Dedicated Next landing endpoint. No Electron channel parameters.
    pub landing_next: String,
    pub landing_native_nightly: String,
    /// The Stable selection that Electron reads too.
    pub landing_latest: String,
    /// `…/repos/evb0110/evb-viewer/releases/tags/` (tag appended).
    pub github_release_by_tag: String,
    /// `https://github.com/evb0110/evb-viewer/releases/download/` (tag/name appended).
    pub github_download: String,
    /// Origins a GitHub download may redirect to, each ending in `/`.
    pub github_asset_origins: Vec<String>,
    /// The Stable download mirror (tag/name appended). It answers with one
    /// redirect to the same path under `mirror_objects`, plus a signature.
    pub mirror_releases: String,
    pub mirror_objects: String,
}

impl Endpoints {
    pub fn production() -> Self {
        Self {
            landing_native_nightly: "https://evb-viewer.com/api/releases/native-nightly".to_owned(),
            landing_next: "https://evb-viewer.com/api/releases/next".to_owned(),
            landing_latest: "https://evb-viewer.com/api/releases/latest".to_owned(),
            github_release_by_tag: "https://api.github.com/repos/evb0110/evb-viewer/releases/tags/"
                .to_owned(),
            github_download: "https://github.com/evb0110/evb-viewer/releases/download/".to_owned(),
            github_asset_origins: vec![
                "https://release-assets.githubusercontent.com/".to_owned(),
                "https://objects.githubusercontent.com/".to_owned(),
            ],
            // Kept equal to packages/contracts/updateMirrorDefaults.mjs.
            mirror_releases:
                "https://vps-420c0bae.vps.ovh.net/api/mss-backend/api/evb-viewer/releases/"
                    .to_owned(),
            mirror_objects: "https://mss-backend.storage.yandexcloud.net/evb-viewer/releases/"
                .to_owned(),
        }
    }

    #[cfg(feature = "fixture")]
    pub fn loopback(origin: &str) -> Self {
        Self {
            landing_native_nightly: format!("{origin}/landing/api/releases/native-nightly"),
            landing_next: format!("{origin}/landing/api/releases/next"),
            landing_latest: format!("{origin}/landing/api/releases/latest"),
            github_release_by_tag: format!("{origin}/api/repos/evb0110/evb-viewer/releases/tags/"),
            github_download: format!("{origin}/gh/evb0110/evb-viewer/releases/download/"),
            github_asset_origins: vec![format!("{origin}/assets/")],
            mirror_releases: format!("{origin}/mirror/releases/"),
            mirror_objects: format!("{origin}/objects/releases/"),
        }
    }
}

/// Which single redirect a request may take.
#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    /// The answer must come from the requested URL itself.
    Direct,
    /// One redirect into one of these origins.
    Origins(&'a [String]),
}

#[derive(Debug)]
pub(crate) enum TransportError {
    /// Network, timeout, TLS or a server status the caller should retry later.
    Unavailable(String),
    /// A redirect outside the route, or a malformed one.
    Redirect(String),
    /// A body longer or shorter than its bound, or a wrong Content-Length.
    Length(String),
    /// The received bytes could not be written, for example on a full disk.
    Sink(String),
    /// The caller cancelled the transfer.
    Cancelled,
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message)
            | Self::Redirect(message)
            | Self::Length(message)
            | Self::Sink(message) => formatter.write_str(message),
            Self::Cancelled => formatter.write_str("transfer cancelled"),
        }
    }
}

/// Where a download goes. Some servers can only send a file from its start.
pub(crate) trait Sink: Write {
    /// Forgets everything written so far.
    fn restart(&mut self) -> io::Result<()>;
}

/// Which source finished a download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadOutcome {
    /// Bytes were streamed into this call's `sink`.
    Completed,
    /// The fallback hook finished and staged the file from another source.
    OtherSource,
}

/// Hook invoked once when a slow primary download has a second source to try.
type TryOther<'a, P> = &'a mut dyn FnMut(Option<u128>, &mut P) -> Result<bool, TransportError>;

/// Speed monitoring for a download. Only active when a second source exists.
pub(crate) enum Pace<'a, P> {
    /// No speed limit (no second source, or already committed to this source).
    Unlimited,
    /// Primary with a second source waiting. After `SLOW_AFTER`, if the rest
    /// would take longer than `SLOW_REMAINING`, try the other source once.
    Primary {
        window_start: Option<Instant>,
        window_bytes: u64,
        try_other: TryOther<'a, P>,
    },
    /// Speculative try of the second source. Must prove faster within
    /// `MIRROR_PROBE`, and afterwards stay at least as fast as `primary_eta_us`
    /// over every `SLOW_AFTER` window, or we abort and continue the first.
    Challenger {
        window_start: Instant,
        window_bytes: u64,
        proved: bool,
        primary_eta_us: Option<u128>,
    },
}

impl<'a, P> Pace<'a, P> {
    pub(crate) fn primary(try_other: TryOther<'a, P>) -> Self {
        Self::Primary {
            window_start: None,
            window_bytes: 0,
            try_other,
        }
    }

    pub(crate) fn challenger(primary_eta_us: Option<u128>) -> Self {
        Self::Challenger {
            window_start: Instant::now(),
            window_bytes: 0,
            proved: false,
            primary_eta_us,
        }
    }
}

/// What a download keeps from one try to the next.
#[derive(Default)]
struct Transfer {
    received: u64,
    /// The strong ETag of the received bytes. Without one they cannot be continued.
    etag: Option<String>,
    reported: u8,
    /// The highest percentage of all tries, `None` until the server has
    /// answered with the file.
    furthest: Option<u8>,
}

/// What ends a request that takes too long.
#[derive(Clone, Copy)]
enum Limit {
    Total(Duration),
    Silence(Duration),
}

pub(crate) struct Fetched {
    pub status: u16,
    pub retry_at: Option<SystemTime>,
    pub body: Vec<u8>,
    pub set_cookies: Vec<String>,
    /// The website's `x-evb-release-catalog` header.
    pub catalog: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Transport {
    agent: ureq::Agent,
}

impl Transport {
    pub fn production() -> Self {
        Self::new(RootCerts::WebPki, ureq::Proxy::try_from_env())
    }

    pub fn through(proxy: Option<&str>) -> Result<Self, TransportError> {
        let proxy = proxy
            .map(ureq::Proxy::new)
            .transpose()
            .map_err(|_| TransportError::Unavailable("the proxy address is unusable".into()))?;
        Ok(Self::new(RootCerts::WebPki, proxy))
    }

    #[cfg(feature = "fixture")]
    pub fn loopback(ca_der: &[u8]) -> Self {
        let certificate = ureq::tls::Certificate::from_der(ca_der).to_owned();
        Self::new(RootCerts::new_with_certs(&[certificate]), None)
    }

    fn new(roots: RootCerts, proxy: Option<ureq::Proxy>) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(roots)
            .build();
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(proxy)
            .tls_config(tls)
            .user_agent(USER_AGENT)
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .build()
            .into();
        Self { agent }
    }

    /// The same routes and trust with connections of its own.
    pub fn reconnected(&self) -> Self {
        Self {
            agent: ureq::Agent::new_with_config(self.agent.config().clone()),
        }
    }

    /// Ends every running and later request, also one that waits for a
    /// server which has stopped sending.
    pub fn close(&self) {
        self.agent.clone().shutdown();
    }

    /// GETs at most `limit` bytes. Non-2xx statuses are returned, not raised,
    /// so callers can tell a paused rollout (503) from a broken one.
    pub fn get_bounded(
        &self,
        url: &str,
        route: Route<'_>,
        headers: &[(&str, &str)],
        limit: u64,
    ) -> Result<Fetched, TransportError> {
        let mut response = self.call(url, route, headers, Limit::Total(METADATA_TIMEOUT))?;
        let status = response.status().as_u16();
        let set_cookies = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_owned))
            .collect();
        let catalog = response
            .headers()
            .get("x-evb-release-catalog")
            .and_then(|value| value.to_str().ok().map(str::to_owned));
        if status != 200 {
            let headers = response.headers();
            let seconds = |name: &str| {
                let value = headers.get(name)?.to_str().ok()?.parse().ok()?;
                Some(Duration::from_secs(value))
            };
            let retry_at = seconds("retry-after")
                .and_then(|delay| SystemTime::now().checked_add(delay))
                .or_else(|| {
                    if headers.get("x-ratelimit-remaining")? != "0" {
                        return None;
                    }
                    SystemTime::UNIX_EPOCH.checked_add(seconds("x-ratelimit-reset")?)
                });
            return Ok(Fetched {
                status,
                retry_at,
                body: Vec::new(),
                set_cookies,
                catalog,
            });
        }
        if let Some(length) = content_length(&response)?
            && length > limit
        {
            return Err(TransportError::Length(format!(
                "{url} declares {length} bytes, limit {limit}"
            )));
        }
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(limit + 1)
            .read_to_end(&mut body)
            .map_err(|error| TransportError::Unavailable(format!("{url}: {error}")))?;
        if body.len() as u64 > limit {
            return Err(TransportError::Length(format!(
                "{url} exceeded {limit} bytes"
            )));
        }
        Ok(Fetched {
            status,
            retry_at: None,
            body,
            set_cookies,
            catalog,
        })
    }

    /// Streams exactly `expected` bytes into `sink`. A download that breaks off
    /// or falls silent is tried again and continues where it stopped, if the
    /// server still has the same file.
    /// Calls `progress` on every chunk (with `Some(percent)` when whole
    /// percentage advances and `None` otherwise) and aborts immediately when
    /// `progress` returns `ControlFlow::Break(())`.
    pub fn download<P>(
        &self,
        url: &str,
        route: Route<'_>,
        expected: u64,
        sink: &mut dyn Sink,
        mut pace: Pace<'_, P>,
        progress: &mut P,
    ) -> Result<DownloadOutcome, TransportError>
    where
        P: FnMut(Option<u8>) -> ControlFlow<()>,
    {
        let mut transfer = Transfer::default();
        let mut pauses = DOWNLOAD_PAUSES.iter();
        loop {
            let before = transfer.furthest;
            let result = self.try_download(
                url,
                route,
                expected,
                &mut transfer,
                sink,
                &mut pace,
                progress,
            );
            // A source that never sent the file, or a speculative mirror try
            // that has not yet proven faster (or slowed below the first), is
            // not worth waiting for.
            if transfer.furthest.is_none()
                || matches!(pace, Pace::Challenger { proved: false, .. })
                || !matches!(result, Err(TransportError::Unavailable(_)))
            {
                return result;
            }
            if transfer.furthest > before {
                pauses = DOWNLOAD_PAUSES.iter();
            }
            let Some(&pause) = pauses.next() else {
                return result;
            };
            let resume = Instant::now() + pause;
            loop {
                if progress(None).is_break() {
                    return Err(TransportError::Cancelled);
                }
                let left = resume.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                thread::sleep(left.min(CANCEL_POLL));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_download<P>(
        &self,
        url: &str,
        route: Route<'_>,
        expected: u64,
        transfer: &mut Transfer,
        sink: &mut dyn Sink,
        pace: &mut Pace<'_, P>,
        progress: &mut P,
    ) -> Result<DownloadOutcome, TransportError>
    where
        P: FnMut(Option<u8>) -> ControlFlow<()>,
    {
        if progress(None).is_break() {
            return Err(TransportError::Cancelled);
        }
        let range = format!("bytes={}-", transfer.received);
        let known = transfer.etag.take().filter(|_| transfer.received > 0);
        let headers = match &known {
            Some(etag) => vec![("Range", range.as_str()), ("If-Range", etag.as_str())],
            None => Vec::new(),
        };
        let answer = self.call(url, route, &headers, Limit::Silence(DOWNLOAD_SILENCE));
        let mut response = match answer {
            Ok(response) => response,
            Err(error) => {
                transfer.etag = known;
                if progress(None).is_break() {
                    return Err(TransportError::Cancelled);
                }
                return Err(error);
            }
        };
        if progress(None).is_break() {
            return Err(TransportError::Cancelled);
        }
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            value.to_str().ok().map(str::to_owned)
        };
        let etag = header("etag").filter(|etag| etag.starts_with('"'));
        match response.status().as_u16() {
            200 => {
                if transfer.received > 0 {
                    sink.restart().map_err(|error| {
                        TransportError::Sink(format!("restarting {url}: {error}"))
                    })?;
                    transfer.received = 0;
                    transfer.reported = 0;
                    match pace {
                        Pace::Primary { window_bytes, .. }
                        | Pace::Challenger { window_bytes, .. } => *window_bytes = 0,
                        Pace::Unlimited => {}
                    }
                }
                transfer.furthest = transfer.furthest.max(Some(0));
            }
            206 if known.is_some() => {
                let rest = format!("bytes {}-{}/{expected}", transfer.received, expected - 1);
                // The next try then asks for the whole file.
                if etag != known || header("content-range") != Some(rest) {
                    return Err(TransportError::Unavailable(format!(
                        "{url} did not continue the same file"
                    )));
                }
            }
            status => {
                transfer.etag = known;
                return Err(TransportError::Unavailable(format!(
                    "{url} answered HTTP {status}"
                )));
            }
        }
        transfer.etag = etag;
        let remaining = expected - transfer.received;
        if let Some(length) = content_length(&response)?
            && length != remaining
        {
            return Err(TransportError::Length(format!(
                "{url} declares {length} bytes, expected {remaining}"
            )));
        }
        if let Pace::Primary { window_start, .. } = pace {
            window_start.get_or_insert_with(Instant::now);
        }
        let mut reader = response.body_mut().as_reader().take(remaining + 1);
        let mut buffer = vec![0_u8; 256 * 1024];
        loop {
            if progress(None).is_break() {
                return Err(TransportError::Cancelled);
            }
            let read = match reader.read(&mut buffer) {
                Ok(read) => read,
                Err(_) if progress(None).is_break() => return Err(TransportError::Cancelled),
                Err(_) if transfer.received == expected => break,
                Err(error) => {
                    return Err(TransportError::Unavailable(format!("{url}: {error}")));
                }
            };
            if read == 0 {
                break;
            }
            if transfer.received + read as u64 > expected {
                return Err(TransportError::Length(format!(
                    "{url} sent more than {expected} bytes"
                )));
            }
            sink.write_all(&buffer[..read])
                .map_err(|error| TransportError::Sink(format!("writing {url}: {error}")))?;
            transfer.received += read as u64;
            // The authenticated asset size is bounded to 1 GiB. Report only
            // whole percentage changes, even on a fragmented connection, while
            // checking cancellation on every read chunk.
            let percent = (transfer.received * 100 / expected) as u8;
            let tick = if percent > transfer.reported {
                transfer.reported = percent;
                transfer.furthest = transfer.furthest.max(Some(percent));
                Some(percent)
            } else {
                None
            };
            if progress(tick).is_break() {
                return Err(TransportError::Cancelled);
            }
            let left = expected - transfer.received;
            if left > 0 {
                match pace {
                    Pace::Unlimited => {}
                    Pace::Primary {
                        window_start,
                        window_bytes,
                        ..
                    } => {
                        *window_bytes += read as u64;
                        let start = *window_start.get_or_insert_with(Instant::now);
                        let elapsed = start.elapsed();
                        if elapsed >= SLOW_AFTER {
                            let primary_eta = eta_us(left, *window_bytes, elapsed);
                            if is_too_slow(primary_eta) {
                                let Pace::Primary { try_other, .. } =
                                    std::mem::replace(pace, Pace::Unlimited)
                                else {
                                    unreachable!();
                                };
                                if try_other(primary_eta, progress)? {
                                    return Ok(DownloadOutcome::OtherSource);
                                }
                            } else {
                                *window_start = Some(Instant::now());
                                *window_bytes = 0;
                            }
                        }
                    }
                    Pace::Challenger {
                        window_start,
                        window_bytes,
                        proved,
                        primary_eta_us,
                    } => {
                        *window_bytes += read as u64;
                        let elapsed = window_start.elapsed();
                        let limit = if *proved { SLOW_AFTER } else { MIRROR_PROBE };
                        if elapsed >= limit {
                            let mirror_eta = eta_us(left, *window_bytes, elapsed);
                            let keep = if *proved {
                                !slower_than_primary(mirror_eta, *primary_eta_us)
                            } else {
                                is_faster_than_primary(mirror_eta, *primary_eta_us)
                            };
                            if keep {
                                *proved = true;
                                *window_start = Instant::now();
                                *window_bytes = 0;
                            } else {
                                *proved = false;
                                return Err(TransportError::Unavailable(format!(
                                    "{url} is no faster than the first source"
                                )));
                            }
                        }
                    }
                }
            }
        }
        if transfer.received < expected {
            return Err(TransportError::Unavailable(format!(
                "{url} ended after {} of {expected} bytes",
                transfer.received
            )));
        }
        Ok(DownloadOutcome::Completed)
    }

    /// The redirect target gets the same headers. A request that carries a
    /// cookie or credential must therefore take `Route::Direct`.
    fn call(
        &self,
        url: &str,
        route: Route<'_>,
        headers: &[(&str, &str)],
        limit: Limit,
    ) -> Result<ureq::http::Response<ureq::Body>, TransportError> {
        let first = self.send(url, headers, limit)?;
        if !first.status().is_redirection() {
            return Ok(first);
        }
        let location = first
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                TransportError::Redirect(format!("{url} redirected without a usable Location"))
            })?
            .to_owned();
        let allowed = match route {
            Route::Direct => false,
            Route::Origins(origins) => {
                matches!(first.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                    && origins
                        .iter()
                        .any(|origin| location.starts_with(origin.as_str()))
            }
        };
        if !allowed {
            return Err(TransportError::Redirect(format!(
                "{url} redirected outside its pinned route"
            )));
        }
        // Signed Location queries must never end up in diagnostics.
        let second = self.send(&location, headers, limit).map_err(|_| {
            TransportError::Unavailable(format!("{url} redirect target unavailable"))
        })?;
        if second.status().is_redirection() {
            return Err(TransportError::Redirect(format!("{url} redirected twice")));
        }
        Ok(second)
    }

    fn send(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        limit: Limit,
    ) -> Result<ureq::http::Response<ureq::Body>, TransportError> {
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let config = request.config();
        let config = match limit {
            Limit::Total(limit) => config.timeout_global(Some(limit)),
            Limit::Silence(limit) => config.timeout_per_read(Some(limit)),
        };
        config
            .build()
            .call()
            .map_err(|error| TransportError::Unavailable(format!("{url}: {error}")))
    }
}

fn eta_us(remaining: u64, bytes: u64, elapsed: Duration) -> Option<u128> {
    if remaining == 0 {
        return Some(0);
    }
    if bytes == 0 {
        return None;
    }
    let elapsed_us = elapsed.as_micros().max(1);
    Some(u128::from(remaining).saturating_mul(elapsed_us) / u128::from(bytes))
}

fn is_too_slow(eta: Option<u128>) -> bool {
    eta.is_none_or(|eta| eta > SLOW_REMAINING.as_micros())
}

fn is_faster_than_primary(mirror_eta: Option<u128>, primary_eta: Option<u128>) -> bool {
    let Some(mirror_eta) = mirror_eta else {
        return false;
    };
    !is_too_slow(Some(mirror_eta))
        || primary_eta.is_none_or(|primary_eta| mirror_eta.saturating_mul(2) <= primary_eta)
}

fn slower_than_primary(mirror_eta: Option<u128>, primary_eta: Option<u128>) -> bool {
    match (mirror_eta, primary_eta) {
        (None, _) => true,
        (Some(mirror_eta), None) => is_too_slow(Some(mirror_eta)),
        (Some(mirror_eta), Some(primary_eta)) => mirror_eta > primary_eta,
    }
}

fn content_length(
    response: &ureq::http::Response<ureq::Body>,
) -> Result<Option<u64>, TransportError> {
    let Some(value) = response.headers().get("content-length") else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(Some)
        .ok_or_else(|| TransportError::Length("invalid Content-Length".to_owned()))
}
