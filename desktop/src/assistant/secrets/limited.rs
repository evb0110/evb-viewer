//! The system's credential service behind one thread and a time limit. A service can hang, or wait
//! for a password, for as long as it likes: its caller gets an answer in time, and nothing piles up
//! behind it. One call runs at a time, so a write that ends late cannot replace a newer one.
use super::{Credentials, Failure};
use std::{
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Long enough to type a password.
pub(super) const LIMIT: Duration = Duration::from_secs(60);

static SYSTEM: LazyLock<Arc<Line>> = LazyLock::new(|| Arc::new(Line::start()));

type Call = Box<dyn FnOnce() + Send>;

pub(super) struct Line {
    calls: mpsc::Sender<Call>,
    /// Since when the current call runs.
    running: Arc<Mutex<Option<Instant>>>,
}

pub(super) fn unanswered() -> Failure {
    Failure::Unavailable("the keyring does not answer".into())
}

impl Line {
    pub(super) fn start() -> Self {
        let (calls, waiting) = mpsc::channel::<Call>();
        let _ = crate::worker::builder("evb-keyring").spawn(move || {
            for call in waiting {
                call();
            }
        });
        Self {
            calls,
            running: Arc::default(),
        }
    }

    fn ask<T: Send + 'static>(
        &self,
        limit: Duration,
        run: impl FnOnce() -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let hangs = |since: Instant| since.elapsed() >= limit;
        if self.running.lock().unwrap().is_some_and(hangs) {
            return Err(unanswered());
        }
        let (tell, told) = mpsc::channel();
        let wanted = Arc::new(AtomicBool::new(true));
        let (asked, running) = (wanted.clone(), self.running.clone());
        let call: Call = Box::new(move || {
            // Its caller has given up: it must not write behind their back.
            if !asked.load(Ordering::SeqCst) {
                return;
            }
            *running.lock().unwrap() = Some(Instant::now());
            let result = run();
            *running.lock().unwrap() = None;
            let _ = tell.send(result);
        });
        let _ = self.calls.send(call);
        told.recv_timeout(limit).unwrap_or_else(|_| {
            wanted.store(false, Ordering::SeqCst);
            Err(unanswered())
        })
    }
}

pub(super) struct Limited<C> {
    line: Arc<Line>,
    limit: Duration,
    credentials: Arc<C>,
}

impl<C: Credentials + 'static> Limited<C> {
    pub(super) fn system(credentials: C) -> Self {
        Self::new(SYSTEM.clone(), LIMIT, Arc::new(credentials))
    }

    pub(super) fn new(line: Arc<Line>, limit: Duration, credentials: Arc<C>) -> Self {
        Self {
            line,
            limit,
            credentials,
        }
    }
}

impl<C: Credentials + 'static> Credentials for Limited<C> {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
        let credentials = self.credentials.clone();
        let (service, account) = (service.to_owned(), account.to_owned());
        self.line
            .ask(self.limit, move || credentials.get(&service, &account))
    }

    fn set(&self, service: &str, account: &str, label: &str, secret: &str) -> Result<(), Failure> {
        let credentials = self.credentials.clone();
        let [service, account, label, secret] =
            [service, account, label, secret].map(str::to_owned);
        self.line.ask(self.limit, move || {
            credentials.set(&service, &account, &label, &secret)
        })
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
        let credentials = self.credentials.clone();
        let (service, account) = (service.to_owned(), account.to_owned());
        self.line
            .ask(self.limit, move || credentials.delete(&service, &account))
    }
}
