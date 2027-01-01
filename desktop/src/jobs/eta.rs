//! How long a job still takes, from the pages it has finished. Every display of a running job
//! asks this one estimate, so the same run never shows two different times.
use crate::{ocr::session::fill, shell::catalog::Strings};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// No time is shown before the job has done this much.
const MIN_PAGES: u32 = 5;
const MIN_TIME: Duration = Duration::from_secs(10);
/// The speed is that of the last pages, since pages of one book differ.
const RECENT_PAGES: u32 = 48;
const MINUTE: u64 = 60;
const STEP: u64 = 10;

#[derive(Default)]
pub struct Estimate {
    total: u32,
    started: Option<(Instant, u32)>,
    /// Pages finished by a moment: the last `RECENT_PAGES`, oldest first.
    recent: VecDeque<(Instant, u32)>,
    activity: Option<Instant>,
    shown: Option<f64>,
    higher: Option<(Instant, u32)>,
}

impl Estimate {
    /// Notes that `done` of `total` pages are finished. Another total or a lower count is another
    /// phase, whose speed is measured from its own start.
    pub fn observe(&mut self, done: u32, total: u32) {
        self.observe_at(done, total, Instant::now());
    }

    pub(crate) fn observe_at(&mut self, done: u32, total: u32, now: Instant) {
        let last = self.recent.back().map(|(_, done)| *done);
        if self.total != total || last.is_none_or(|last| done < last) {
            *self = Self {
                total,
                started: Some((now, done)),
                recent: VecDeque::from([(now, done)]),
                ..Self::default()
            };
            return;
        }
        self.activity = Some(now);
        if last == Some(done) {
            return;
        }
        self.recent.push_back((now, done));
        while self
            .recent
            .get(1)
            .is_some_and(|(_, first)| done - first >= RECENT_PAGES)
        {
            self.recent.pop_front();
        }
        let (Some((started, first)), Some((from, before))) = (self.started, self.recent.front())
        else {
            return;
        };
        if done - first < MIN_PAGES || now.duration_since(started) < MIN_TIME {
            return;
        }
        let page = now.duration_since(*from).as_secs_f64() / f64::from(done - before);
        let left = page * f64::from(total.saturating_sub(done));
        let elapsed = now
            .duration_since(self.recent[self.recent.len() - 2].0)
            .as_secs_f64();
        let countdown = self.shown.map_or(left, |last| (last - elapsed).max(0.));
        self.shown = Some(if left > countdown * 1.25 {
            let (since, count) = *self.higher.get_or_insert((now, done));
            if done - count >= 2 || now.duration_since(since) >= MIN_TIME {
                self.higher = None;
                left
            } else {
                countdown
            }
        } else {
            self.higher = None;
            countdown.min(left)
        });
    }

    fn finished(&self) -> bool {
        self.recent
            .back()
            .is_some_and(|(_, done)| *done >= self.total)
    }

    /// Goes on at `at` after a pause that does not count.
    fn resume(&mut self, at: Instant) {
        let Some(pause) = self
            .recent
            .back()
            .map(|(last, _)| at.saturating_duration_since(*last))
        else {
            return;
        };
        if let Some((started, _)) = &mut self.started {
            *started += pause;
        }
        if let Some(active) = &mut self.activity {
            *active += pause;
        }
        if let Some((since, _)) = &mut self.higher {
            *since += pause;
        }
        for (at, _) in &mut self.recent {
            *at += pause;
        }
    }

    /// Zero means waiting for progress. Finished jobs have no estimate.
    pub fn left(&self) -> Option<u64> {
        self.left_at(Instant::now())
    }

    fn left_at(&self, now: Instant) -> Option<u64> {
        self.countdown().and_then(|time| time.left_at(now))
    }

    /// Just what the window needs to count down between two reports.
    pub fn countdown(&self) -> Option<Countdown> {
        let &(last, done) = self.recent.back()?;
        if done >= self.total {
            return None;
        }
        let shown = self.shown?;
        let (from, before) = *self.recent.front()?;
        let page = last.duration_since(from).as_secs_f64() / f64::from(done - before);
        Some(Countdown {
            last,
            active: self.activity.unwrap_or(last),
            shown,
            stall: (3. * page).max(10.),
        })
    }

    /// `text` with the time left after it, once that is known.
    pub fn after(&self, text: String, strings: &Strings) -> String {
        with_time(text, self.left(), strings)
    }
}

pub struct Countdown {
    last: Instant,
    active: Instant,
    shown: f64,
    stall: f64,
}

impl Countdown {
    pub fn left(&self) -> Option<u64> {
        self.left_at(Instant::now())
    }

    fn left_at(&self, now: Instant) -> Option<u64> {
        let idle = now.saturating_duration_since(self.last).as_secs_f64();
        let quiet = now.saturating_duration_since(self.active).as_secs_f64();
        Some(if quiet >= self.stall * 3. {
            0
        } else if quiet >= self.stall {
            rounded(self.shown + quiet)
        } else if idle >= self.stall {
            // Frames keep arriving, but the number of whole files no longer predicts the time.
            return None;
        } else {
            rounded(self.shown - idle)
        })
    }
}

/// A job of two steps that take turns, each with counts for the whole job. Their pages do not take
/// the same time, so each step has its own speed, without the time the other one took.
#[derive(Default)]
pub struct Turns {
    steps: [Estimate; 2],
    step: usize,
}

impl Turns {
    /// Notes that `step` (0 or 1) has finished `done` of `total` pages.
    pub fn observe(&mut self, step: usize, done: u32, total: u32) {
        self.observe_at(step, done, total, Instant::now());
    }

    fn observe_at(&mut self, step: usize, done: u32, total: u32, now: Instant) {
        if self.step != step {
            let since = self.steps[self.step].recent.back().map(|(at, _)| *at);
            if let Some(since) = since {
                self.steps[step].resume(since);
            }
            self.step = step;
        }
        self.steps[step].observe_at(done, total, now);
    }

    /// Seconds left of both steps, once the speed of each one that has pages left is known. The
    /// first step may not take part at all.
    pub fn left(&self) -> Option<u64> {
        let [first, _] = &self.steps;
        let read = |index: usize| {
            let job = &self.steps[index];
            if index == self.step {
                job.left()
            } else {
                job.left_at(job.recent.back()?.0)
            }
        };
        let first = if first.total == 0 || first.finished() {
            0
        } else {
            match read(0)? {
                0 => return Some(0),
                n => n,
            }
        };
        read(1).map(|n| if n == 0 { 0 } else { first + n })
    }
}

fn rounded(left: f64) -> u64 {
    let step = if left > 1800. {
        300
    } else if left > (MINUTE - STEP) as f64 {
        MINUTE
    } else {
        STEP
    };
    ((left / step as f64).ceil() as u64).max(1) * step
}

/// "about 12 min left".
pub fn phrase(left: u64, strings: &Strings) -> String {
    if left == 0 {
        strings.text("scanCleanup.activity.etaWaiting").to_owned()
    } else if left >= MINUTE {
        fill(
            strings.text("scanCleanup.activity.etaMinutes"),
            &[("minutes", strings.format_uint(left.div_ceil(MINUTE)))],
        )
    } else {
        fill(
            strings.text("scanCleanup.activity.etaSeconds"),
            &[("seconds", strings.format_uint(left))],
        )
    }
}

pub fn with_time(text: String, left: Option<u64>, strings: &Strings) -> String {
    match left {
        Some(left) => format!("{text} · {}", phrase(left, strings)),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pages `from..=to` finish one after another, `page` apart.
    fn run(estimate: &mut Estimate, now: &mut Instant, from: u32, to: u32, total: u32, page: f64) {
        for done in from..=to {
            *now += Duration::from_secs_f64(page);
            estimate.observe_at(done, total, *now);
        }
    }

    #[test]
    fn a_time_appears_after_five_pages_and_ten_seconds() {
        let mut now = Instant::now();
        let mut estimate = Estimate::default();
        estimate.observe_at(0, 100, now);
        run(&mut estimate, &mut now, 1, 4, 100, 6.0);
        assert_eq!(estimate.left(), None, "four pages say too little");
        run(&mut estimate, &mut now, 5, 5, 100, 6.0);
        assert_eq!(estimate.left(), Some(600), "95 pages at 6 s are 9.5 min");

        let mut quick = Estimate::default();
        quick.observe_at(0, 1000, now);
        run(&mut quick, &mut now, 1, 9, 1000, 1.0);
        assert_eq!(quick.left(), None, "nine seconds say too little");
        run(&mut quick, &mut now, 10, 10, 1000, 1.0);
        assert!(quick.left().is_some());
    }

    #[test]
    fn the_speed_is_that_of_the_last_pages() {
        let mut now = Instant::now();
        let mut estimate = Estimate::default();
        estimate.observe_at(0, 200, now);
        run(&mut estimate, &mut now, 1, 50, 200, 1.0);
        run(&mut estimate, &mut now, 51, 110, 200, 10.0);
        assert_eq!(estimate.left(), Some(900), "90 pages at 10 s");
    }

    #[test]
    fn the_time_counts_in_tens_at_the_end() {
        let mut now = Instant::now();
        let mut estimate = Estimate::default();
        estimate.observe_at(0, 120, now);
        run(&mut estimate, &mut now, 1, 14, 120, 6.0);
        let before = estimate.left().unwrap();
        run(&mut estimate, &mut now, 15, 15, 120, 6.0);
        assert_eq!(estimate.left(), Some(before));
        run(&mut estimate, &mut now, 16, 114, 120, 6.0);
        assert_eq!(estimate.left(), Some(40));
        run(&mut estimate, &mut now, 115, 120, 120, 6.0);
        assert_eq!(estimate.left(), None, "a finished job has no time left");
    }

    #[test]
    fn mixed_pages_count_down_and_a_stall_eventually_waits() {
        let mut now = Instant::now();
        let mut estimate = Estimate::default();
        estimate.observe_at(0, 160, now);
        let mut times = Vec::new();
        for done in 1..=120 {
            let seconds = [1.8, 0.2, 1.5, 0.5][(done - 1) as usize % 4];
            run(&mut estimate, &mut now, done, done, 160, seconds);
            times.extend(estimate.left_at(now));
        }
        assert!(times.windows(2).filter(|pair| pair[1] > pair[0]).count() <= 1);
        assert!(times.last().unwrap().abs_diff(40) < 8);
        assert!(estimate.left_at(now + Duration::from_secs(12)) > estimate.left_at(now));
        assert_eq!(estimate.left_at(now + Duration::from_secs(31)), Some(0));
    }

    #[test]
    fn tiff_frames_show_activity_without_completing_an_input() {
        let mut now = Instant::now();
        let mut estimate = Estimate::default();
        estimate.observe_at(0, 50, now);
        run(&mut estimate, &mut now, 1, 10, 50, 1.);
        for frame in 1..=60 {
            now += Duration::from_secs(1);
            estimate.observe_at(10, 50, now);
            if frame >= 10 {
                assert_eq!(estimate.left_at(now), None);
            }
        }
        assert_eq!(estimate.left_at(now + Duration::from_secs(31)), Some(0));
    }

    #[test]
    fn another_phase_starts_again() {
        let mut now = Instant::now();
        let mut estimate = Estimate::default();
        estimate.observe_at(0, 50, now);
        run(&mut estimate, &mut now, 1, 20, 50, 2.0);
        assert!(estimate.left().is_some());
        estimate.observe_at(0, 50, now);
        assert_eq!(estimate.left(), None);
        run(&mut estimate, &mut now, 1, 20, 50, 2.0);
        assert!(estimate.left().is_some());
        estimate.observe_at(21, 80, now);
        assert_eq!(estimate.left(), None);
    }

    #[test]
    fn steps_that_take_turns_keep_their_own_speed() {
        const PAGES: u32 = 10_000;
        const WINDOW: u32 = 1024;
        let mut now = Instant::now();
        let mut turns = Turns::default();
        turns.observe_at(0, 0, PAGES, now);
        for from in (0..PAGES).step_by(WINDOW as usize) {
            let to = (from + WINDOW).min(PAGES);
            for (step, page) in [(0, 0.5), (1, 2.0)] {
                if (from, step) == (0, 1) {
                    turns.observe_at(1, 0, PAGES, now);
                }
                for done in from + 1..=to {
                    now += Duration::from_secs_f64(page);
                    turns.observe_at(step, done, PAGES, now);
                    if from == 0 && (step == 0 || done < MIN_PAGES) {
                        assert_eq!(turns.left(), None, "cleaning has no speed yet");
                        continue;
                    }
                    let (measured, converted) = if step == 0 { (done, from) } else { (to, done) };
                    if converted == PAGES {
                        assert_eq!(turns.left(), None, "nothing is left");
                        continue;
                    }
                    let real =
                        f64::from(PAGES - measured) * 0.5 + f64::from(PAGES - converted) * 2.0;
                    let left = turns.left().unwrap() as f64;
                    assert!(
                        (left - real).abs() <= real * 0.12 + 120.0,
                        "{measured} measured, {converted} converted: {left} s, not {real} s"
                    );
                }
            }
        }
    }

    #[test]
    fn a_job_without_the_first_step_has_the_time_of_the_second() {
        let mut now = Instant::now();
        let mut turns = Turns::default();
        turns.observe_at(1, 0, 100, now);
        for done in 1..=40 {
            now += Duration::from_secs(6);
            turns.observe_at(1, done, 100, now);
        }
        assert_eq!(turns.left(), Some(360));
    }

    #[test]
    fn the_time_reads_in_the_language_of_the_app() {
        let strings = |code| Strings::new(crate::shell::catalog::language(code));
        let line = |left, code| with_time("7/90".into(), left, &strings(code));
        assert_eq!(line(Some(720), "en"), "7/90 · about 12 min left");
        assert_eq!(line(Some(40), "en"), "7/90 · about 40 s left");
        assert_eq!(line(Some(60), "de"), "7/90 · noch etwa 1 min");
        assert_eq!(line(None, "en"), "7/90");
    }
}
