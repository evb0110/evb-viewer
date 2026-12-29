//! The anonymous daily usage count of `usagePing.ts`, gated as Electron
//! gates it (section 12.1, third control). `usageCountEnabled` defaults on;
//! the runtime must be a released build (not EVB Viewer Next or a
//! development build), outside automation and CI, and not disabled by
//! `EVB_USAGE_PING_DISABLED`. The first attempt comes 60 s after start, then
//! hourly; at most one count is sent per UTC day, and a day is recorded only
//! after the endpoint accepted it. The count carries the version, OS,
//! architecture and distribution, and whether the ISO week and UTC month are
//! new: no path, document, query or identifier. Diagnostics consent
//! (`clientDiagnosticsPreference`) is a separate preference this never reads.
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const INITIAL_DELAY: Duration = Duration::from_secs(60);
pub const INTERVAL: Duration = Duration::from_secs(3600);
pub const DEFAULT_ENDPOINT: &str = "https://stats.evb-viewer.com/api/send";
pub const DESKTOP_WEBSITE_ID: &str = "6e36ef5a-d77e-4150-adc2-fe0aade06c0e";
const HOSTNAME: &str = "desktop.evb-viewer.com";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub enabled: bool,
    pub day: Option<String>,
    pub week: Option<String>,
    pub month: Option<String>,
}

impl State {
    /// The settings fields, with the contract's patterns.
    pub fn from_settings(data: &Value) -> Self {
        let digits = |b: &[u8]| b.iter().all(u8::is_ascii_digit);
        let pattern = |key: &str, ok: fn(&[u8], fn(&[u8]) -> bool) -> bool| {
            data[key]
                .as_str()
                .filter(|s| ok(s.as_bytes(), digits))
                .map(str::to_owned)
        };
        Self {
            enabled: data["usageCountEnabled"].as_bool().unwrap_or(true),
            day: pattern("usageCountLastSentDay", |b, digits| {
                b.len() == 10
                    && digits(&b[0..4])
                    && b[4] == b'-'
                    && digits(&b[5..7])
                    && b[7] == b'-'
                    && digits(&b[8..10])
            }),
            week: pattern("usageCountLastSentWeek", |b, digits| {
                b.len() == 8 && digits(&b[0..4]) && &b[4..6] == b"-W" && digits(&b[6..8])
            }),
            month: pattern("usageCountLastSentMonth", |b, digits| {
                b.len() == 7 && digits(&b[0..4]) && b[4] == b'-' && digits(&b[5..7])
            }),
        }
    }
}

/// EVB Viewer counts, EVB Viewer Next never does. Settings shows the switch
/// under the same rule.
pub fn counts(product: &str) -> bool {
    product != crate::version::NEXT_NAME
}

pub struct Runtime {
    /// `version::product_name()`; EVB Viewer Next never sends.
    pub product: &'static str,
    pub packaged: bool,
    pub automation: bool,
    pub ci: bool,
    pub disabled: bool,
}

impl Runtime {
    pub fn allowed(&self) -> bool {
        counts(self.product) && self.packaged && !self.automation && !self.ci && !self.disabled
    }

    pub fn current(automation: bool) -> Self {
        let flag = |name: &str| {
            std::env::var(name).is_ok_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        };
        Self {
            product: crate::version::product_name(),
            packaged: crate::version::is_packaged(),
            automation,
            ci: std::env::var("CI").is_ok_and(|v| !v.is_empty()),
            disabled: flag("EVB_USAGE_PING_DISABLED"),
        }
    }
}

fn civil(time: SystemTime) -> (i64, u32, u32, i64) {
    let days = (time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, days)
}

pub fn day_key(time: SystemTime) -> String {
    let (y, m, d, _) = civil(time);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn month_key(time: SystemTime) -> String {
    let (y, m, _, _) = civil(time);
    format!("{y:04}-{m:02}")
}

/// `getIsoWeekKey`: the ISO week of the UTC date.
pub fn week_key(time: SystemTime) -> String {
    let (_, _, _, days) = civil(time);
    // 1970-01-01 was a Thursday; ISO weekday 1..=7.
    let weekday = (days + 3).rem_euclid(7) + 1;
    let thursday = days + 4 - weekday;
    let (year, _, _, _) = civil(UNIX_EPOCH + Duration::from_secs((thursday * 86_400) as u64));
    let jan1 = days_from_civil(year, 1, 1);
    let week = (thursday - jan1) / 7 + 1;
    format!("{year:04}-W{week:02}")
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub struct Count {
    pub version: String,
    pub os: &'static str,
    pub arch: &'static str,
    pub distribution: &'static str,
}

impl Count {
    pub fn this_build() -> Self {
        Self {
            version: crate::version::APP_VERSION.into(),
            os: match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32",
                other => other,
            },
            arch: match std::env::consts::ARCH {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                other => other,
            },
            distribution: match option_env!("EVB_APP_DISTRIBUTION") {
                Some("store") if cfg!(windows) => "msstore",
                Some("store") => "mas",
                _ => "standalone",
            },
        }
    }
}

/// `buildUmamiPayload` for the `desktop_active` event.
pub fn body(website: &str, count: &Count, new_week: bool, new_month: bool) -> Value {
    json!({"type": "event", "payload": {
        "website": website, "hostname": HOSTNAME, "url": "/desktop", "name": "desktop_active",
        "data": {"version": count.version, "os": count.os, "arch": count.arch,
            "distribution": count.distribution, "newWeek": new_week, "newMonth": new_month},
    }})
}

pub trait Sender {
    fn send(&self, endpoint: &str, body: &Value) -> bool;
}

/// One attempt, `executePing`. Returns the periods to record after a success.
pub fn attempt(
    runtime: &Runtime,
    state: &State,
    now: SystemTime,
    endpoint: &str,
    website: &str,
    count: &Count,
    sender: &dyn Sender,
) -> Option<(String, String, String)> {
    if !runtime.allowed() || !state.enabled {
        return None;
    }
    let day = day_key(now);
    if state.day.as_deref() == Some(day.as_str()) {
        return None;
    }
    if endpoint.is_empty() || website.is_empty() {
        return None;
    }
    let (week, month) = (week_key(now), month_key(now));
    let payload = body(
        website,
        count,
        state.week.as_deref() != Some(week.as_str()),
        state.month.as_deref() != Some(month.as_str()),
    );
    sender
        .send(endpoint, &payload)
        .then_some((day, week, month))
}

/// When attempts are due: 60 s after start, then every hour.
pub fn due(elapsed: Duration, last: Option<Duration>) -> bool {
    match last {
        None => elapsed >= INITIAL_DELAY,
        Some(last) => elapsed >= last + INTERVAL,
    }
}

/// How long to wait until the next usage-count attempt is due.
pub fn next_wait(elapsed: Duration, last: Option<Duration>) -> Duration {
    match last {
        None => INITIAL_DELAY.saturating_sub(elapsed),
        Some(last) => last.saturating_add(INTERVAL).saturating_sub(elapsed),
    }
}

/// Asks for the user's choice right before a count goes out: it can have changed since the attempt
/// was queued.
pub struct WhileAllowed<S>(pub Arc<AtomicBool>, pub S);

impl<S: Sender> Sender for WhileAllowed<S> {
    fn send(&self, endpoint: &str, body: &Value) -> bool {
        self.0.load(Ordering::Relaxed) && self.1.send(endpoint, body)
    }
}

/// The HTTPS sender for released builds. Bodies are JSON sent as text, as
/// the shared sender does to avoid a CORS preflight.
pub struct Https;

impl Sender for Https {
    fn send(&self, endpoint: &str, body: &Value) -> bool {
        let Ok(url) = url::Url::parse(endpoint) else {
            return false;
        };
        if !matches!(url.scheme(), "https" | "http") {
            return false;
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .max_redirects(0)
            .build()
            .into();
        agent
            .post(endpoint)
            .header("Content-Type", "text/plain;charset=UTF-8")
            .send(body.to_string())
            .is_ok_and(|r| r.status().is_success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::http::{self, Cancel, Handler, Request, Response};
    use std::sync::Mutex;

    /// A loopback stand-in for the endpoint that records what reaches it.
    struct Recorder(Mutex<Vec<Value>>, bool);

    impl Handler for Recorder {
        fn handle(&self, request: Request, _: &Cancel) -> Response {
            self.0
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&request.body).unwrap_or_default());
            Response::json(if self.1 { 200 } else { 500 }, &json!({}))
        }
    }

    fn at(day: &str, seconds: u64) -> SystemTime {
        let (y, m, d) = (
            day[0..4].parse().unwrap(),
            day[5..7].parse().unwrap(),
            day[8..10].parse().unwrap(),
        );
        UNIX_EPOCH + Duration::from_secs(days_from_civil(y, m, d) as u64 * 86_400 + seconds)
    }

    fn released() -> Runtime {
        Runtime {
            product: "EVB Viewer",
            packaged: true,
            automation: false,
            ci: false,
            disabled: false,
        }
    }

    #[test]
    fn a_released_next_build_makes_no_attempt_and_stable_may() {
        let attempted = |product| {
            let runtime = Runtime {
                product,
                ..released()
            };
            struct Accepts;
            impl Sender for Accepts {
                fn send(&self, _: &str, _: &Value) -> bool {
                    true
                }
            }
            attempt(
                &runtime,
                &State::from_settings(&json!({})),
                at("2026-12-22", 0),
                DEFAULT_ENDPOINT,
                DESKTOP_WEBSITE_ID,
                &Count::this_build(),
                &Accepts,
            )
            .is_some()
        };
        assert!(!attempted(crate::version::NEXT_NAME));
        assert!(attempted("EVB Viewer"));
    }

    #[gpui::test]
    fn a_count_that_waits_is_not_sent_once_the_setting_is_off(cx: &mut gpui::TestAppContext) {
        use crate::shell::settings::{PreferenceEdit, Settings};
        struct Counted(std::sync::atomic::AtomicUsize);
        impl Sender for Counted {
            fn send(&self, _: &str, _: &Value) -> bool {
                self.0.fetch_add(1, Ordering::Relaxed);
                true
            }
        }
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| cx.set_global(Settings::load(Some(dir.path()))));
        let (state, consent) = cx.read(|cx| {
            let settings = cx.global::<Settings>();
            (
                State::from_settings(settings.raw()),
                settings.usage_consent(),
            )
        });
        assert!(state.enabled);
        let sender = WhileAllowed(consent, Counted(Default::default()));
        let attempts = |enabled| {
            cx.update(|cx| Settings::set_preference(PreferenceEdit::UsageCount(enabled), cx));
            cx.run_until_parked();
            // Reading the settings again keeps the same answer for who asked before.
            cx.update(Settings::reload);
            let recorded = attempt(
                &released(),
                &state,
                at("2026-12-22", 0),
                DEFAULT_ENDPOINT,
                DESKTOP_WEBSITE_ID,
                &Count::this_build(),
                &sender,
            );
            let sent = sender.1.0.load(Ordering::Relaxed);
            (recorded.is_some(), sent)
        };
        assert_eq!(attempts(false), (false, 0));
        assert_eq!(attempts(true), (true, 1));

        // Another program changed the file, so the refusal is not saved before the Retry above.
        let file = dir.path().join("settings.json");
        std::fs::write(&file, r#"{"usageCountEnabled":true}"#).unwrap();
        assert_eq!(attempts(false), (false, 1));
        cx.run_until_parked();
        assert!(!cx.read(|cx| cx.global::<Settings>().active.usage_count));
        assert!(!Settings::load(Some(dir.path())).active.usage_count);
    }

    /// Simulates a session on a fake clock: one attempt whenever one is due.
    fn session(
        start: SystemTime,
        minutes: u64,
        runtime: &Runtime,
        state: &mut State,
        endpoint: &str,
        sender: &dyn Sender,
    ) -> Vec<u64> {
        let mut attempts = Vec::new();
        let mut last = None;
        for second in 0..=minutes * 60 {
            let elapsed = Duration::from_secs(second);
            if due(elapsed, last) {
                last = Some(elapsed);
                attempts.push(second);
                let now = start + elapsed;
                if let Some((day, week, month)) = attempt(
                    runtime,
                    state,
                    now,
                    endpoint,
                    DESKTOP_WEBSITE_ID,
                    &Count::this_build(),
                    sender,
                ) {
                    state.day = Some(day);
                    state.week = Some(week);
                    state.month = Some(month);
                }
            }
        }
        attempts
    }

    struct Loopback(String);

    impl Sender for Loopback {
        fn send(&self, _: &str, body: &Value) -> bool {
            Https.send(&self.0, body)
        }
    }

    #[test]
    fn counts_once_per_utc_day_after_sixty_seconds_and_never_without_consent() {
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new()), true));
        let server = http::Server::bind(0, |_| recorder.clone()).unwrap();
        let endpoint = format!("http://127.0.0.1:{}/api/send", server.port());
        let sender = Loopback(endpoint.clone());
        // Fresh UTC period, consent on by default, released runtime.
        let mut state = State::from_settings(&json!({}));
        assert!(state.enabled);
        let start = at("2026-12-16", 10 * 3600);
        let attempts = session(start, 125, &released(), &mut state, &endpoint, &sender);
        assert_eq!(attempts, [60, 3660, 7260]);
        let sent = recorder.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "suppressed after the first success");
        assert_eq!(sent[0]["payload"]["name"], "desktop_active");
        assert_eq!(sent[0]["payload"]["data"]["newWeek"], true);
        assert_eq!(state.day.as_deref(), Some("2026-12-16"));
        assert_eq!(state.week.as_deref(), Some("2026-W51"));
        let keys: Vec<&String> = sent[0]["payload"]["data"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(
            keys,
            [
                "version",
                "os",
                "arch",
                "distribution",
                "newWeek",
                "newMonth"
            ]
        );
        // The next UTC day counts again, with the same week.
        session(
            at("2026-12-17", 0),
            2,
            &released(),
            &mut state,
            &endpoint,
            &sender,
        );
        let sent = recorder.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["payload"]["data"]["newWeek"], false);

        // Opt-out under identical conditions: attempts are due, nothing is sent.
        recorder.0.lock().unwrap().clear();
        let mut off = State::from_settings(&json!({"usageCountEnabled": false}));
        session(start, 125, &released(), &mut off, &endpoint, &sender);
        assert!(recorder.0.lock().unwrap().is_empty());
        assert_eq!(off.day, None);
        // Next, development, automation, CI and the disable variable send nothing.
        for runtime in [
            Runtime {
                packaged: false,
                ..released()
            },
            Runtime {
                automation: true,
                ..released()
            },
            Runtime {
                ci: true,
                ..released()
            },
            Runtime {
                disabled: true,
                ..released()
            },
        ] {
            let mut fresh = State::from_settings(&json!({}));
            session(start, 125, &runtime, &mut fresh, &endpoint, &sender);
        }
        assert!(recorder.0.lock().unwrap().is_empty());
        // A refused count records nothing, so the next attempt retries.
        let refusing = Arc::new(Recorder(Mutex::new(Vec::new()), false));
        let failing = http::Server::bind(0, |_| refusing.clone()).unwrap();
        let endpoint = format!("http://127.0.0.1:{}/api/send", failing.port());
        let mut retry = State::from_settings(&json!({}));
        session(
            start,
            65,
            &released(),
            &mut retry,
            &endpoint,
            &Loopback(endpoint.clone()),
        );
        assert_eq!(refusing.0.lock().unwrap().len(), 2);
        assert_eq!(retry.day, None);
    }

    #[test]
    fn period_keys_match_the_typescript_helpers() {
        assert_eq!(week_key(at("2021-01-03", 0)), "2020-W53");
        assert_eq!(week_key(at("2021-01-04", 0)), "2021-W01");
        assert_eq!(week_key(at("2026-12-31", 0)), "2026-W53");
        assert_eq!(week_key(at("2027-01-01", 0)), "2026-W53");
        assert_eq!(day_key(at("2024-02-29", 86_399)), "2024-02-29");
        assert_eq!(month_key(at("2026-12-20", 0)), "2026-12");

        for damaged in ["202éW12", "2026-é1", "abcd-Wef"] {
            let state = State::from_settings(&json!({
                "usageCountLastSentDay": "2026-ab-20",
                "usageCountLastSentWeek": damaged,
                "usageCountLastSentMonth": "2026-ab",
            }));
            assert_eq!(state.day, None);
            assert_eq!(state.week, None);
            assert_eq!(state.month, None);
        }
        let valid = State::from_settings(&json!({
            "usageCountLastSentDay": "2026-12-20",
            "usageCountLastSentWeek": "2026-W51",
            "usageCountLastSentMonth": "2026-12",
        }));
        assert_eq!(valid.day.as_deref(), Some("2026-12-20"));
        assert_eq!(valid.week.as_deref(), Some("2026-W51"));
        assert_eq!(valid.month.as_deref(), Some("2026-12"));
    }

    #[test]
    fn next_wait_sleeps_until_initial_delay_then_interval() {
        assert_eq!(next_wait(Duration::ZERO, None), INITIAL_DELAY);
        assert_eq!(
            next_wait(Duration::from_secs(25), None),
            INITIAL_DELAY - Duration::from_secs(25)
        );
        assert_eq!(next_wait(INITIAL_DELAY, None), Duration::ZERO);
        assert_eq!(next_wait(INITIAL_DELAY, Some(INITIAL_DELAY)), INTERVAL);
        assert_eq!(
            next_wait(
                INITIAL_DELAY + Duration::from_secs(1800),
                Some(INITIAL_DELAY)
            ),
            INTERVAL - Duration::from_secs(1800)
        );
        assert_eq!(
            next_wait(INITIAL_DELAY + INTERVAL, Some(INITIAL_DELAY)),
            Duration::ZERO
        );
    }
}
