//! Where a combine or an image import is, in the words and the bar the reader sees. Combine and
//! opening an image as a document both show it.
use crate::{engine, shell::catalog::Strings};
use futures::{Stream, StreamExt, channel::mpsc::UnboundedReceiver, stream};
use std::time::{Duration, Instant};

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
}

#[derive(Clone, Debug)]
pub struct Progress {
    step: Step,
    /// The pages of each file, once its directory was read.
    pages: Vec<Option<u32>>,
    /// The first counted step: when, and the share of the work done by then.
    began: Option<(Instant, f32)>,
    /// The time left, and when it was worked out. It changes at most once a second.
    left: Option<(Instant, Duration)>,
}

impl Progress {
    pub fn new(files: usize) -> Self {
        Self {
            step: Step::Reading,
            pages: vec![None; files],
            began: None,
            left: None,
        }
    }

    pub fn engine(&mut self, event: &engine::Progress, now: Instant) {
        let file = event.input.unwrap_or(event.completed) as usize;
        if let (Some(pages), Some(known)) = (event.pages, self.pages.get_mut(file)) {
            *known = Some(pages);
        }
        match event.phase.as_deref() {
            Some("reading-pages") => return,
            Some("writing") => {
                self.step = Step::Writing;
                return;
            }
            _ => {}
        }
        self.step = Step::Pages {
            file: file.min(self.pages.len().saturating_sub(1)),
            page: if event.input.is_none() && file >= self.pages.len() {
                self.pages.last().copied().flatten().unwrap_or(1)
            } else {
                event.page.unwrap_or(0)
            },
        };
        let share = self.share();
        let (began, from) = *self.began.get_or_insert((now, share));
        let spent = now.saturating_duration_since(began);
        let due = self
            .left
            .is_none_or(|(at, _)| now.saturating_duration_since(at) >= Duration::from_secs(1));
        if spent >= MEASURED.0 && share - from >= MEASURED.1 && due {
            let left = spent.mul_f32(((1. - share) / (share - from)).max(0.));
            self.left = Some((now, left));
        }
    }

    /// The result is made and the application takes it over.
    pub fn opening(&mut self) {
        self.step = Step::Opening;
    }

    /// The part of all pages that is done; a file of an unknown number of pages counts as one.
    fn share(&self) -> f32 {
        let Step::Pages { file, page } = self.step else {
            return 0.;
        };
        let weight = |pages: &Option<u32>| f64::from(pages.unwrap_or(1).max(1));
        let done: f64 = self.pages.iter().take(file).map(weight).sum::<f64>()
            + f64::from(page).min(self.pages.get(file).map_or(0., weight));
        let all: f64 = self.pages.iter().map(weight).sum();
        (done / all.max(1.)) as f32
    }

    /// How far the bar is, or `None` for a bar that moves without an end.
    pub fn fraction(&self) -> Option<f32> {
        let counted = self.pages.len() > 1 || self.pages.iter().any(Option::is_some);
        (matches!(self.step, Step::Pages { .. }) && counted).then(|| self.share())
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
            Step::Opening => return strings.text("emptyState.openingDocument").to_owned(),
            Step::Pages { file, page } => (file, page),
        };
        let mut parts = Vec::new();
        if let Some(pages) = self.pages.get(file).copied().flatten() {
            let page = page.clamp(1, pages.max(1));
            parts.push(of(
                "combinePdf.progressPage",
                "{page}",
                page.into(),
                pages.into(),
            ));
        }
        if self.pages.len() > 1 {
            let (at, total) = (file as u64 + 1, self.pages.len() as u64);
            parts.push(of("combinePdf.progressFile", "{file}", at, total));
        }
        if parts.is_empty() {
            return strings.text("combinePdf.progressReading").to_owned();
        }
        if let Some((_, left)) = self.left {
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

/// What the worker says, no more than a step apart. Progress that was overtaken is dropped; the
/// ending never is.
pub fn paced<T: 'static>(
    events: UnboundedReceiver<Ran<T>>,
    executor: gpui::BackgroundExecutor,
) -> impl Stream<Item = Ran<T>> + Unpin {
    Box::pin(stream::unfold(
        (events, executor),
        |(mut events, executor)| async move {
            let mut event = events.next().await?;
            if matches!(event, Ran::Progress(_)) {
                executor.timer(STEP).await;
                while matches!(event, Ran::Progress(_))
                    && let Ok(next) = events.try_recv()
                {
                    event = next;
                }
            }
            Some((event, (events, executor)))
        },
    ))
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
        let mut progress = Progress::new(1);
        assert_eq!(progress.line(&strings), "Reading pages…");
        assert_eq!(progress.fraction(), None, "the bar moves without an end");

        progress.engine(
            &event(Some("reading-pages"), Some(0), None, Some(2280)),
            start,
        );
        assert_eq!(progress.line(&strings), "Reading pages…");
        progress.engine(&event(Some("pages"), Some(0), None, None), start);
        assert_eq!(progress.line(&strings), "Page 1 of 2,280");
        assert_eq!(progress.fraction(), Some(0.));

        let after = |seconds| start + Duration::from_secs(seconds);
        progress.engine(&event(Some("pages"), Some(0), Some(100), None), after(1));
        assert_eq!(progress.line(&strings), "Page 100 of 2,280", "too early");
        let early = progress.fraction().unwrap();
        progress.engine(&event(Some("pages"), Some(0), Some(412), None), after(40));
        assert_eq!(
            progress.line(&strings),
            "Page 412 of 2,280 · about 4 min left"
        );
        assert!(progress.fraction().unwrap() > early);
        progress.engine(&event(Some("pages"), Some(0), Some(2200), None), after(214));
        assert_eq!(
            progress.line(&strings),
            "Page 2,200 of 2,280 · about 10 s left"
        );

        progress.engine(&event(Some("writing"), None, None, None), after(220));
        assert_eq!(progress.line(&strings), "Writing the PDF…");
        assert_eq!(progress.fraction(), None);
        progress.opening();
        assert_eq!(progress.line(&strings), "Opening document...");
        assert_eq!(progress.fraction(), None);
    }

    #[test]
    fn several_files_name_the_file_and_the_bar_never_goes_back() {
        let strings = Strings::default();
        let now = Instant::now();
        let mut progress = Progress::new(3);
        progress.engine(&event(Some("reading-pages"), Some(1), None, Some(8)), now);
        let mut last = 0.;
        let mut seen = |progress: &Progress, line: &str| {
            assert_eq!(progress.line(&strings), line);
            let fraction = progress.fraction().unwrap();
            assert!(fraction >= last, "{line}: {fraction} after {last}");
            last = fraction;
        };
        progress.engine(&event(Some("pages"), Some(0), None, None), now);
        seen(&progress, "File 1 of 3");
        // A file that says nothing of its pages reports only that it is done.
        progress.engine(&event(None, None, None, None), now);
        for page in [1, 8] {
            progress.engine(&event(Some("pages"), Some(1), Some(page), None), now);
            seen(&progress, &format!("Page {page} of 8 · File 2 of 3"));
        }
        let mut done = event(None, None, None, None);
        done.completed = 3;
        progress.engine(&done, now);
        seen(&progress, "File 3 of 3");
        assert_eq!(progress.fraction(), Some(1.));
    }

    #[gpui::test]
    async fn overtaken_progress_is_dropped_and_the_ending_is_not(cx: &mut gpui::TestAppContext) {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let mut events = paced(rx, cx.executor());
        let mut progress = Progress::new(1);
        let now = Instant::now();
        progress.engine(&event(Some("reading-pages"), Some(0), None, Some(500)), now);
        let mut say = |pages: std::ops::RangeInclusive<u32>| {
            for page in pages {
                progress.engine(&event(Some("pages"), Some(0), Some(page), None), now);
                tx.unbounded_send(Ran::Progress(progress.clone())).unwrap();
            }
        };
        say(1..=100);
        let strings = Strings::default();
        let Some(Ran::Progress(shown)) = events.next().await else {
            panic!("progress comes first");
        };
        assert_eq!(shown.line(&strings), "Page 100 of 500");
        say(101..=500);
        tx.unbounded_send(Ran::Done(7)).unwrap();
        assert!(matches!(events.next().await, Some(Ran::Done(7))));
    }
}
