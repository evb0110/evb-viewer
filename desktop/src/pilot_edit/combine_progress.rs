//! Where a combine or an image import is, in the words and the bar the reader sees. Combine, Insert
//! and opening an image as a document show it.
use crate::{engine, shell::catalog::Strings};
use futures::{
    Stream, StreamExt,
    channel::mpsc::{UnboundedSender, unbounded},
    stream,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The least time between two shown steps: ten a second.
const STEP: Duration = Duration::from_millis(100);
/// How long, and over how much of the work, the speed is measured before a time left is shown.
const MEASURED: (Duration, f32) = (Duration::from_secs(5), 0.01);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Reading,
    /// Work on file `file`, counted from 0, whose first `page` pages are done.
    Pages {
        file: usize,
        page: u32,
    },
    Writing,
    Opening,
    Finishing,
    WaitingForSpace,
}

/// Counts what the engine says. It stays with the worker, which passes on the small `Progress`.
pub struct Counter {
    /// The pages of each file that said so before the work began. It counts as so many; any other
    /// file counts as one, also when its pages become known later, so the bar never goes back.
    weights: Vec<Option<u32>>,
    all: u64,
    /// The file that is worked on and its pages that are done, once one is.
    place: Option<(usize, u32)>,
    /// The weight of the files before it.
    before: u64,
    /// The first counted step: when, and the share of the work done by then.
    began: Option<(Instant, f32)>,
    /// When the time left was worked out. It changes at most once a second.
    told: Option<Instant>,
    at: Progress,
}

impl Counter {
    pub fn new(files: usize) -> Self {
        Self {
            weights: vec![None; files],
            all: files as u64,
            place: None,
            before: 0,
            began: None,
            told: None,
            at: Progress::new(files),
        }
    }

    pub fn engine(&mut self, event: &engine::Progress, now: Instant) -> Progress {
        let input = event.input.unwrap_or(event.completed) as usize;
        match event.phase.as_deref() {
            Some("reading-pages") => {
                if let (Step::Reading, Some(pages), Some(known)) =
                    (self.at.step, event.pages, self.weights.get_mut(input))
                {
                    self.all += u64::from(pages.max(1)) - weight(*known);
                    *known = Some(pages);
                    self.at.counted = true;
                }
                return self.at;
            }
            Some("writing") => {
                self.at.step = Step::Writing;
                return self.at;
            }
            _ => {}
        }
        let file = input.min(self.weights.len().saturating_sub(1));
        let (from, seen) = self.place.unwrap_or_default();
        if file < from {
            return self.at;
        }
        self.before += self.weights[from..file]
            .iter()
            .map(|pages| weight(*pages))
            .sum::<u64>();
        let known = self.weights.get(file).copied().flatten();
        let same = self.place.is_some() && file == from;
        let kept = self.at.pages.filter(|_| same);
        self.at.pages = event.pages.or(kept).or(known);
        let page = if input >= self.weights.len() {
            self.at.pages.unwrap_or(1)
        } else {
            event.page.unwrap_or(0)
        };
        let page = if same { page.max(seen) } else { page };
        self.place = Some((file, page));
        self.at.step = Step::Pages { file, page };
        let part = f64::from(page) / f64::from(self.at.pages.unwrap_or(1).max(1));
        let done = self.before as f64 + part.min(1.) * weight(known) as f64;
        self.at.share = (done / self.all.max(1) as f64) as f32;
        self.time_left(now);
        self.at
    }

    fn time_left(&mut self, now: Instant) {
        let share = self.at.share;
        let (began, from) = *self.began.get_or_insert((now, share));
        let spent = now.saturating_duration_since(began);
        let due = self
            .told
            .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(1));
        if spent >= MEASURED.0 && share - from >= MEASURED.1 && due {
            self.told = Some(now);
            self.at.left = Some(spent.mul_f32(((1. - share) / (share - from)).max(0.)));
        }
    }

    /// The result is made and the application takes it over.
    pub fn opening(&mut self) -> Progress {
        self.at.step = Step::Opening;
        self.at
    }
}

fn weight(pages: Option<u32>) -> u64 {
    pages.unwrap_or(1).max(1).into()
}

/// One moment of the work.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    step: Step,
    files: usize,
    /// The pages of the current file, once known.
    pages: Option<u32>,
    /// Whether a file told its pages before the work began.
    counted: bool,
    share: f32,
    left: Option<Duration>,
}

impl Progress {
    pub fn new(files: usize) -> Self {
        Self {
            step: Step::Reading,
            files,
            pages: None,
            counted: false,
            share: 0.,
            left: None,
        }
    }

    /// Image runs between PDFs are converted separately during insertion.
    pub(super) fn in_batch(mut self, offset: usize, total: usize) -> Option<Self> {
        if self.files == total {
            return Some(self);
        }
        let Step::Pages { file, .. } = &mut self.step else {
            return None;
        };
        *file += offset;
        self.share = (offset as f32 + self.share * self.files as f32) / total as f32;
        self.files = total;
        self.left = None;
        Some(self)
    }

    /// The files are read, and their pages go into the document.
    pub fn writing(files: usize) -> Self {
        Self {
            step: Step::Writing,
            ..Self::new(files)
        }
    }

    /// The document takes the pages now, so a Cancel would come too late.
    pub fn finishing(files: usize) -> Self {
        Self {
            step: Step::Finishing,
            ..Self::new(files)
        }
    }

    pub fn is_finishing(&self) -> bool {
        self.step == Step::Finishing
    }

    pub fn waiting_for_space(files: usize) -> Self {
        Self {
            step: Step::WaitingForSpace,
            ..Self::new(files)
        }
    }

    pub fn is_waiting_for_space(&self) -> bool {
        self.step == Step::WaitingForSpace
    }

    /// How far the bar is, or `None` for a bar that moves without an end.
    pub fn fraction(&self) -> Option<f32> {
        let counted = self.counted || self.files > 1 || self.pages.is_some();
        (matches!(self.step, Step::Pages { .. }) && counted).then_some(self.share)
    }

    /// "Page 412 of 2,280 · File 2 of 5 · about 3 min left".
    pub fn line(&self, strings: &Strings) -> String {
        let of = |key, name: &str, at: u64, total: u64| {
            strings
                .text(key)
                .replace(name, &strings.format_uint(at))
                .replace("{total}", &strings.format_uint(total))
        };
        let (file, page) = match self.step {
            Step::Reading => return strings.text("combinePdf.progressReading").to_owned(),
            Step::Writing => return strings.text("combinePdf.progressWriting").to_owned(),
            Step::Finishing => return strings.text("pageOps.finishing").to_owned(),
            Step::Opening => return strings.text("emptyState.openingDocument").to_owned(),
            Step::WaitingForSpace => {
                return strings.text("errors.disk.waitingForSpace").to_owned();
            }
            Step::Pages { file, page } => (file, page),
        };
        let mut parts = Vec::new();
        if let Some(pages) = self.pages {
            let page = page.clamp(1, pages.max(1));
            parts.push(of(
                "combinePdf.progressPage",
                "{page}",
                page.into(),
                pages.into(),
            ));
        }
        if self.files > 1 {
            let (at, total) = (file as u64 + 1, self.files as u64);
            parts.push(of("combinePdf.progressFile", "{file}", at, total));
        }
        if parts.is_empty() {
            return strings.text("combinePdf.progressReading").to_owned();
        }
        if let Some(left) = self.left {
            let seconds = left.as_secs();
            // Steps of five seconds, then whole minutes: a figure that changes too often says less.
            parts.push(if seconds < 90 {
                let seconds = seconds.div_ceil(5).max(1) * 5;
                strings
                    .text("scanCleanup.activity.etaSeconds")
                    .replace("{seconds}", &strings.format_uint(seconds))
            } else {
                strings
                    .text("scanCleanup.activity.etaMinutes")
                    .replace("{minutes}", &strings.format_uint(seconds.div_ceil(60)))
            });
        }
        parts.join(" · ")
    }
}

/// What a worker says while it combines, and how it ended.
pub enum Ran<T> {
    Progress(Progress),
    Done(T),
}

enum Sent<T> {
    /// `Reporter::latest` was filled.
    Progress,
    Done(T),
}

/// The worker's end: progress that nobody took yet is replaced, so a slow reader costs nothing.
pub struct Reporter<T> {
    latest: Arc<Mutex<Option<Progress>>>,
    sent: UnboundedSender<Sent<T>>,
}

impl<T> Reporter<T> {
    pub fn progress(&self, at: Progress) {
        let mut latest = self.latest.lock().unwrap();
        if latest.replace(at).is_none() {
            let _ = self.sent.unbounded_send(Sent::Progress);
        }
    }

    pub fn done(self, result: T) {
        let _ = self.sent.unbounded_send(Sent::Done(result));
    }
}

/// A worker's reports, no more than a step apart. Progress that was overtaken is dropped; the
/// ending never is. The stream ends without one when the worker died.
pub fn reports<T: 'static>(
    executor: gpui::BackgroundExecutor,
) -> (Reporter<T>, impl Stream<Item = Ran<T>> + Unpin) {
    let (sent, events) = unbounded::<Sent<T>>();
    let latest = Arc::new(Mutex::new(None));
    let reporter = Reporter {
        latest: latest.clone(),
        sent,
    };
    let events = stream::unfold(
        (events, latest, executor),
        |(mut events, latest, executor)| async move {
            let ran = loop {
                if let Sent::Done(result) = events.next().await? {
                    break Ran::Done(result);
                }
                executor.timer(STEP).await;
                if let Ok(Sent::Done(result)) = events.try_recv() {
                    break Ran::Done(result);
                }
                let newest = latest.lock().unwrap().take();
                if let Some(at) = newest {
                    break Ran::Progress(at);
                }
            };
            Some((ran, (events, latest, executor)))
        },
    );
    (reporter, Box::pin(events))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(
        phase: Option<&str>,
        input: Option<u32>,
        page: Option<u32>,
        pages: Option<u32>,
    ) -> engine::Progress {
        engine::Progress {
            completed: input.unwrap_or(0),
            total: 1,
            phase: phase.map(str::to_owned),
            page,
            input,
            pages,
        }
    }

    #[test]
    fn one_long_file_counts_its_pages_then_tells_the_time_left() {
        let strings = Strings::default();
        let start = Instant::now();
        let mut counter = Counter::new(1);
        let progress = Progress::new(1);
        assert_eq!(progress.line(&strings), "Reading pages…");
        assert_eq!(progress.fraction(), None, "the bar moves without an end");

        let progress = counter.engine(
            &event(Some("reading-pages"), Some(0), None, Some(2280)),
            start,
        );
        assert_eq!(progress.line(&strings), "Reading pages…");
        let progress = counter.engine(&event(Some("pages"), Some(0), None, None), start);
        assert_eq!(progress.line(&strings), "Page 1 of 2,280");
        assert_eq!(progress.fraction(), Some(0.));

        let after = |seconds| start + Duration::from_secs(seconds);
        let progress = counter.engine(&event(Some("pages"), Some(0), Some(100), None), after(1));
        assert_eq!(progress.line(&strings), "Page 100 of 2,280", "too early");
        let early = progress.fraction().unwrap();
        let progress = counter.engine(&event(Some("pages"), Some(0), Some(412), None), after(40));
        assert_eq!(
            progress.line(&strings),
            "Page 412 of 2,280 · about 4 min left"
        );
        assert!(progress.fraction().unwrap() > early);
        let progress = counter.engine(&event(Some("pages"), Some(0), Some(2200), None), after(214));
        assert_eq!(
            progress.line(&strings),
            "Page 2,200 of 2,280 · about 10 s left"
        );

        let progress = counter.engine(&event(Some("writing"), None, None, None), after(220));
        assert_eq!(progress.line(&strings), "Writing the PDF…");
        assert_eq!(progress.fraction(), None);
        let progress = counter.opening();
        assert_eq!(progress.line(&strings), "Opening document...");
        assert_eq!(progress.fraction(), None);
    }

    #[test]
    fn several_files_name_the_file_and_the_bar_never_goes_back() {
        let strings = Strings::default();
        let now = Instant::now();
        let mut counter = Counter::new(3);
        counter.engine(&event(Some("reading-pages"), Some(1), None, Some(8)), now);
        let mut last = 0.;
        let mut seen = |progress: Progress, line: &str| {
            assert_eq!(progress.line(&strings), line);
            let fraction = progress.fraction().unwrap();
            assert!(fraction >= last, "{line}: {fraction} after {last}");
            last = fraction;
        };
        let at = counter.engine(&event(Some("pages"), Some(0), None, None), now);
        seen(at, "File 1 of 3");
        // A file that says nothing of its pages reports only that it is done.
        counter.engine(&event(None, None, None, None), now);
        for page in [1, 8] {
            let at = counter.engine(&event(Some("pages"), Some(1), Some(page), None), now);
            seen(at, &format!("Page {page} of 8 · File 2 of 3"));
        }
        let mut done = event(None, None, None, None);
        done.completed = 3;
        let at = counter.engine(&done, now);
        seen(at, "File 3 of 3");
        assert_eq!(at.fraction(), Some(1.));
    }

    #[test]
    fn a_page_count_that_comes_late_keeps_the_bar_where_it_is() {
        let strings = Strings::default();
        let now = Instant::now();
        // A PDF, then a DjVu of 100 pages, which tells its pages only when its turn comes.
        let mut counter = Counter::new(2);
        let mut done = event(None, None, None, None);
        done.completed = 1;
        assert_eq!(counter.engine(&done, now).fraction(), Some(0.5));
        for (page, share) in [(1, 0.505), (50, 0.75), (100, 1.)] {
            let at = counter.engine(&event(Some("pages"), Some(1), Some(page), Some(100)), now);
            assert_eq!(at.fraction(), Some(share));
            assert_eq!(
                at.line(&strings),
                format!("Page {page} of 100 · File 2 of 2")
            );
        }
        // Neither a late report of an earlier page nor one of an earlier file moves it back.
        for old in [
            event(Some("pages"), Some(1), Some(3), None),
            event(Some("pages"), Some(0), None, None),
        ] {
            assert_eq!(counter.engine(&old, now).fraction(), Some(1.));
        }
    }

    #[gpui::test]
    async fn overtaken_progress_is_dropped_and_the_ending_is_not(cx: &mut gpui::TestAppContext) {
        let (reporter, mut events) = reports(cx.executor());
        let mut counter = Counter::new(1);
        let now = Instant::now();
        counter.engine(&event(Some("reading-pages"), Some(0), None, Some(500)), now);
        let mut say = |pages: std::ops::RangeInclusive<u32>| {
            for page in pages {
                let at = counter.engine(&event(Some("pages"), Some(0), Some(page), None), now);
                reporter.progress(at);
            }
        };
        say(1..=100);
        let strings = Strings::default();
        let Some(Ran::Progress(shown)) = events.next().await else {
            panic!("progress comes first");
        };
        assert_eq!(shown.line(&strings), "Page 100 of 500");
        say(101..=300);
        let Some(Ran::Progress(shown)) = events.next().await else {
            panic!("later progress still comes");
        };
        assert_eq!(shown.line(&strings), "Page 300 of 500");
        say(301..=500);
        reporter.done(7);
        assert!(matches!(events.next().await, Some(Ran::Done(7))));
        assert!(events.next().await.is_none());
    }
}
