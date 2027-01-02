//! One open document (O3, D09): the revision it was opened at and the
//! `evb-engine view` process serving it. Cancelling work in flight kills that
//! process and starts a fresh one at the same revision. A reply from an
//! earlier process or for an older view generation never reaches the caller.
use crate::engine::{ComponentGrant, Error, Replies, Reply, ReplyEvent, Request, ViewProcess};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// How long `close` lets the engine exit on its own before killing it.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// One tile of a page: its device size, the PDF-to-device matrix and the
/// slice options, which carry live edits.
pub struct TileRequest {
    pub generation: u64,
    pub page: u32,
    pub matrix: [f64; 6],
    pub width: u32,
    pub height: u32,
    /// A thumbnail: the engine keeps the pages it has prepared instead.
    pub preview: bool,
    /// Text and scans at their exact places, or the scans alone: fitted to the pixels of an
    /// ordinary screen, text is sharper.
    pub exact_placement: bool,
    pub exact_scans: bool,
    /// The tiles of this view still to be requested, `[x, y, width, height]`
    /// from this tile's corner. The engine may draw them all at once.
    pub view: Option<[i32; 4]>,
    /// The tiles that follow this one, in the same form. They are drawn when they are
    /// asked for, but the engine decodes a picture of theirs in one go.
    pub coming: Option<[i32; 4]>,
    /// On white, as pages are painted. Otherwise what nothing covers stays clear.
    pub opaque: bool,
    pub slice: Value,
}

/// One rectangle of a DjVu page at its device size after rotation.
pub struct DjvuTileRequest {
    pub generation: u64,
    pub page: u32,
    pub width: u32,
    pub height: u32,
    /// Clockwise degrees: 0, 90, 180 or 270.
    pub rotation: u16,
    /// `[x, y, width, height]` on the rotated page.
    pub rect: [u32; 4],
}

/// Coalesced waker for a thread blocked in `Session::next_or_wake`.
#[derive(Clone)]
pub struct SessionWake {
    pending: Arc<AtomicBool>,
    sender: Replies,
}

impl SessionWake {
    pub fn wake(&self) {
        if !self.pending.swap(true, Ordering::SeqCst) {
            let _ = self.sender.send(ReplyEvent::Wake);
        }
    }
}

pub struct Session {
    path: PathBuf,
    revision: String,
    /// Sibling files the UI authorized for an indirect DjVu document.
    components: Vec<ComponentGrant>,
    process: Option<ViewProcess>,
    /// Counts the processes this session started. Replies carry theirs.
    epoch: u64,
    /// The newest view generation asked for.
    generation: u64,
    /// The FreeText previews this process holds, by digest. Never send a PDF once per tile.
    appearances: Vec<(String, Intern)>,
    sender: Replies,
    replies: mpsc::Receiver<ReplyEvent>,
    wake_pending: Arc<AtomicBool>,
    /// How many of the next starts the system refuses.
    #[cfg(test)]
    refused_starts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Notified whenever `cancel` is called in unit tests.
    #[cfg(test)]
    on_cancel: Option<mpsc::Sender<u64>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Intern {
    Pending,
    Ready,
    Rejected,
}

impl Session {
    pub fn open(path: PathBuf, revision: String) -> Result<Self, Error> {
        Self::open_with_components(path, revision, Vec::new())
    }

    pub(crate) fn open_with_components(
        path: PathBuf,
        revision: String,
        components: Vec<ComponentGrant>,
    ) -> Result<Self, Error> {
        let (sender, replies) = mpsc::channel();
        let mut session = Self {
            path,
            revision,
            components,
            process: None,
            epoch: 0,
            generation: 0,
            appearances: Vec::new(),
            sender,
            replies,
            wake_pending: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            refused_starts: Default::default(),
            #[cfg(test)]
            on_cancel: None,
        };
        session.start()?;
        Ok(session)
    }

    pub fn waker(&self) -> SessionWake {
        SessionWake {
            pending: self.wake_pending.clone(),
            sender: self.sender.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_replies(replies_in: Vec<Result<Reply, Error>>) -> Self {
        let (sender, replies) = mpsc::channel();
        for reply in replies_in {
            let _ = sender.send(ReplyEvent::Reply(1, reply));
        }
        Self {
            path: "unused.pdf".into(),
            revision: String::new(),
            components: Vec::new(),
            process: None,
            epoch: 1,
            generation: 0,
            appearances: Vec::new(),
            sender,
            replies,
            wake_pending: Arc::new(AtomicBool::new(false)),
            refused_starts: Default::default(),
            on_cancel: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn on_cancel(&mut self, sender: mpsc::Sender<u64>) {
        self.on_cancel = Some(sender);
    }

    #[cfg(test)]
    pub(crate) fn refuse_starts(&mut self, left: std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        self.refused_starts = left;
    }

    #[cfg(test)]
    pub(crate) fn replies_for_test(&self) -> crate::engine::Replies {
        self.sender.clone()
    }

    fn start(&mut self) -> Result<(), Error> {
        self.epoch += 1;
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::{AcqRel, Acquire};
            let refused = self
                .refused_starts
                .try_update(AcqRel, Acquire, |left| left.checked_sub(1));
            if refused.is_ok() {
                return Err(Error::new("refused-in-test", "no memory for a process"));
            }
        }
        let process = ViewProcess::spawn(self.sender.clone(), self.epoch)?;
        self.process = Some(process);
        // A process that never got its document would only hold memory.
        self.send_open().inspect_err(|_| self.end())
    }

    /// Kills the process and returns once it is gone. `restart` starts another.
    pub fn end(&mut self) {
        // One that cannot be killed here is killed again when it is dropped.
        if let Some(process) = self.process.take() {
            let _ = process.kill();
        }
    }

    fn send_open(&mut self) -> Result<(), Error> {
        self.appearances.clear();
        let request = Request::Open {
            path: self.path.clone(),
            revision: self.revision.clone(),
            memory_mb: crate::engine::job_budget(1).memory_mb,
            total_mb: crate::ledger::resources::Resources::scheduling_mb(),
            components: self.components.clone(),
        };
        self.send(self.generation, &request)
    }

    /// Opens the same revision again in the running process with these
    /// sibling grants. A restart keeps them.
    pub fn grant(&mut self, components: Vec<ComponentGrant>) -> Result<(), Error> {
        self.components = components;
        self.send_open()
    }

    /// Cancels all work in flight. Returns once the old process is gone and
    /// a fresh one has been asked to open the same revision.
    pub fn restart(&mut self) -> Result<(), Error> {
        if let Some(process) = self.process.take() {
            process.kill()?;
        }
        self.start()
    }

    pub fn process_id(&self) -> Option<u32> {
        self.process.as_ref().map(ViewProcess::id)
    }

    fn send(&mut self, generation: u64, request: &Request) -> Result<(), Error> {
        self.generation = self.generation.max(generation);
        match &mut self.process {
            Some(process) => process.send(request),
            None => Err(Error::new(
                "ended",
                "the view process ended, restart the session",
            )),
        }
    }

    fn send_pipelined(&mut self, request: &Request) -> Result<(), Error> {
        match &mut self.process {
            Some(process) => process.send(request),
            None => Err(Error::new(
                "ended",
                "the view process ended, restart the session",
            )),
        }
    }

    pub fn render_pipelined(&mut self, tile: TileRequest) -> Result<(), Error> {
        let request = Request::Render {
            generation: tile.generation,
            page: tile.page,
            matrix: tile.matrix,
            width: tile.width,
            height: tile.height,
            opaque: tile.opaque,
            preview: tile.preview,
            exact_placement: tile.exact_placement,
            exact_scans: tile.exact_scans,
            view: tile.view,
            coming: tile.coming,
            slice: tile.slice,
        };
        self.send_pipelined(&request)
    }

    /// Gets a page ready for its tiles, which must ask for the same `slice`.
    pub fn prepare_pipelined(
        &mut self,
        generation: u64,
        page: u32,
        slice: Value,
    ) -> Result<(), Error> {
        self.send_pipelined(&Request::Prepare {
            generation,
            page,
            slice,
        })
    }

    pub fn render_djvu_pipelined(&mut self, tile: DjvuTileRequest) -> Result<(), Error> {
        let [_, _, width, height] = tile.rect;
        let request = Request::DjvuRender {
            generation: tile.generation,
            page: tile.page,
            width: tile.width,
            height: tile.height,
            rotation: tile.rotation,
            rect: tile.rect,
            max_bytes: u64::from(width) * u64::from(height) * 4,
        };
        self.send_pipelined(&request)
    }

    /// Resets the minimum accepted generation floor after draining a pipeline.
    pub fn set_generation_floor(&mut self, floor: u64) {
        self.generation = floor;
    }

    pub fn render(&mut self, tile: TileRequest) -> Result<(), Error> {
        let request = Request::Render {
            generation: tile.generation,
            page: tile.page,
            matrix: tile.matrix,
            width: tile.width,
            height: tile.height,
            opaque: tile.opaque,
            preview: tile.preview,
            exact_placement: tile.exact_placement,
            exact_scans: tile.exact_scans,
            view: tile.view,
            coming: tile.coming,
            slice: tile.slice,
        };
        self.send(tile.generation, &request)
    }

    pub fn render_djvu(&mut self, tile: DjvuTileRequest) -> Result<(), Error> {
        let [_, _, width, height] = tile.rect;
        let request = Request::DjvuRender {
            generation: tile.generation,
            page: tile.page,
            width: tile.width,
            height: tile.height,
            rotation: tile.rotation,
            rect: tile.rect,
            max_bytes: u64::from(width) * u64::from(height) * 4,
        };
        self.send(tile.generation, &request)
    }

    pub fn measure(&mut self, generation: u64, picture: Value) -> Result<(), Error> {
        let request = Request::Measure {
            generation,
            picture,
        };
        self.send(generation, &request)
    }

    /// Asks the open DjVu document one `djvu-read` task.
    pub fn read_djvu(&mut self, generation: u64, task: Value) -> Result<(), Error> {
        self.send(generation, &Request::DjvuRead { generation, task })
    }

    /// Asks the open DjVu document one `djvu-read` task without raising the
    /// minimum accepted generation floor, allowing bounded pipelined reads.
    pub fn read_djvu_pipelined(&mut self, generation: u64, task: Value) -> Result<(), Error> {
        self.send_pipelined(&Request::DjvuRead { generation, task })
    }

    /// Cancels queued work at or below `generation` without restarting the process.
    pub fn cancel(&mut self, generation: u64) -> Result<(), Error> {
        #[cfg(test)]
        if let Some(sender) = &self.on_cancel {
            let _ = sender.send(generation);
        }
        match &mut self.process {
            Some(process) => process.send(&Request::Cancel { generation }),
            None => Ok(()),
        }
    }

    /// Drops what the engine retains for this document.
    pub fn release(&mut self) -> Result<(), Error> {
        self.send(self.generation, &Request::Release)?;
        self.appearances.clear();
        Ok(())
    }

    /// Interns the previews a tile names, one at a time. Returns false while waiting for the engine to
    /// confirm one, or while one of them was rejected; an undo or a new draft may supersede it before its
    /// acknowledgement. A preview no longer named releases them all, so the process holds only what the
    /// view shows.
    pub fn prepare_appearances(&mut self, next: &[(&str, &str)]) -> Result<bool, Error> {
        let named = |digest: &str| next.iter().any(|(wanted, _)| *wanted == digest);
        if self.appearances.iter().any(|(digest, state)| {
            *state == Intern::Pending || (*state == Intern::Rejected && named(digest))
        }) {
            return Ok(false);
        }
        self.appearances
            .retain(|(_, state)| *state == Intern::Ready);
        if self.appearances.iter().any(|(digest, _)| !named(digest)) {
            self.release()?;
        }
        let Some((digest, document)) = next
            .iter()
            .find(|(digest, _)| !self.appearances.iter().any(|(held, _)| held == digest))
        else {
            return Ok(true);
        };
        self.send(
            self.generation,
            &Request::Intern {
                digest: (*digest).to_owned(),
                document: (*document).to_owned(),
            },
        )?;
        self.appearances
            .push(((*digest).to_owned(), Intern::Pending));
        Ok(false)
    }

    pub fn rejected_appearance(&self) -> Option<&str> {
        self.appearances
            .iter()
            .find(|(_, state)| *state == Intern::Rejected)
            .map(|(digest, _)| digest.as_str())
    }

    pub fn read_viewer_data(&mut self, generation: u64, query: Value) -> Result<(), Error> {
        let request = Request::Read {
            generation,
            operation: "readViewerData",
            page: None,
            payload: query,
        };
        self.send(generation, &request)
    }

    /// Returns the next already-queued reply the session still wants without blocking.
    pub fn try_next(&mut self) -> Option<Result<Reply, Error>> {
        loop {
            match self.replies.try_recv() {
                Ok(ReplyEvent::Wake) => {
                    self.wake_pending.store(false, Ordering::SeqCst);
                }
                Ok(ReplyEvent::Reply(epoch, reply)) => {
                    if let Some(reply) = self.accept(epoch, reply) {
                        return Some(reply);
                    }
                }
                Err(_) => return None,
            }
        }
    }

    /// Waits up to `timeout` for the next reply the session still wants. An
    /// error means the process ended or broke the protocol, and it is gone.
    /// Ignores `SessionWake` notices so full waits run to completion.
    pub fn next(&mut self, timeout: Duration) -> Option<Result<Reply, Error>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.replies.recv_timeout(left).ok()? {
                ReplyEvent::Wake => {
                    self.wake_pending.store(false, Ordering::SeqCst);
                }
                ReplyEvent::Reply(epoch, reply) => {
                    if let Some(reply) = self.accept(epoch, reply) {
                        return Some(reply);
                    }
                }
            }
        }
    }

    /// Waits up to `timeout` for the next reply the session still wants,
    /// returning `None` early when woken through `SessionWake`.
    pub fn next_or_wake(&mut self, timeout: Duration) -> Option<Result<Reply, Error>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.replies.recv_timeout(left).ok()? {
                ReplyEvent::Wake => {
                    self.wake_pending.store(false, Ordering::SeqCst);
                    return None;
                }
                ReplyEvent::Reply(epoch, reply) => {
                    if let Some(reply) = self.accept(epoch, reply) {
                        return Some(reply);
                    }
                }
            }
        }
    }

    /// Filters one raw reply: `None` when the session no longer wants it.
    /// An error means the process ended or broke the protocol. The session is
    /// then without one, and the next use starts another.
    pub fn accept(
        &mut self,
        epoch: u64,
        reply: Result<Reply, Error>,
    ) -> Option<Result<Reply, Error>> {
        if !wanted(self.epoch, self.generation, epoch, &reply) {
            return None;
        }
        let reply = match reply {
            Ok(Reply::Interned(digest)) => match self
                .appearances
                .iter_mut()
                .find(|(expected, state)| *state == Intern::Pending && *expected == digest)
            {
                Some((_, state)) => {
                    *state = Intern::Ready;
                    Ok(Reply::Interned(digest))
                }
                None => Err(Error::new(
                    "protocol",
                    "Unexpected appearance acknowledgement",
                )),
            },
            other => other,
        };
        // A rejected preview must not trigger another Intern on every frame.
        // A tile failure has its own generation and cannot reject a preview.
        if matches!(
            &reply,
            Err(_)
                | Ok(Reply::Failed {
                    generation: None,
                    ..
                })
        ) {
            for (_, state) in &mut self.appearances {
                if *state == Intern::Pending {
                    *state = Intern::Rejected;
                }
            }
        }
        match &reply {
            Ok(Reply::Failed { error, .. }) => {
                crate::crash_report::record_engine("view", &error.code, None)
            }
            Err(error) => {
                if let Some(process) = self.process.take() {
                    process.fail(error);
                }
            }
            Ok(_) => {}
        }
        Some(reply)
    }

    /// Ends the session and returns once its engine process is gone.
    pub fn close(mut self) -> Result<(), Error> {
        let Some(mut process) = self.process.take() else {
            return Ok(());
        };
        process.send(&Request::Close)?;
        process.finish(CLOSE_TIMEOUT)
    }
}

/// A reply matters only from the current process and, when it answers a
/// view request, for the newest generation.
fn wanted(epoch: u64, generation: u64, from: u64, reply: &Result<Reply, Error>) -> bool {
    from == epoch
        && match reply {
            Ok(Reply::Tile(tile) | Reply::PartialTile(tile)) => tile.generation >= generation,
            Ok(Reply::DjvuTile(tile)) => tile.generation >= generation,
            Ok(
                Reply::Data { generation: of, .. }
                | Reply::Failed {
                    generation: Some(of),
                    ..
                },
            ) => *of >= generation,
            _ => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Tile;

    fn tile(generation: u64) -> Result<Reply, Error> {
        Ok(Reply::Tile(Tile {
            generation,
            width: 1,
            height: 1,
            reused: false,
            fonts: None,
            pixels: vec![0; 4],
        }))
    }

    #[test]
    fn drops_tiles_of_an_older_generation() {
        assert!(!wanted(1, 5, 1, &tile(4)));
        assert!(wanted(1, 5, 1, &tile(5)));
        let failed = Ok(Reply::Failed {
            generation: Some(4),
            error: Error::new("io", "late"),
        });
        assert!(!wanted(1, 5, 1, &failed));
    }

    #[test]
    fn drops_every_reply_of_a_killed_process() {
        assert!(!wanted(2, 5, 1, &tile(9)));
        assert!(!wanted(2, 5, 1, &Err(Error::new("exited", "killed"))));
        assert!(wanted(2, 5, 2, &Ok(Reply::Opened)));
    }

    fn pending() -> Session {
        let (sender, replies) = mpsc::channel();
        Session {
            path: "unused.pdf".into(),
            revision: String::new(),
            components: Vec::new(),
            process: None,
            epoch: 2,
            generation: 5,
            appearances: vec![("note".into(), Intern::Pending)],
            sender,
            replies,
            wake_pending: Arc::new(AtomicBool::new(false)),
            refused_starts: Default::default(),
            on_cancel: None,
        }
    }

    #[test]
    fn a_refused_preview_is_not_sent_again_on_the_next_frame() {
        let mut session = pending();
        let failure = |generation| {
            Ok(Reply::Failed {
                generation,
                error: Error::new("rejected", "fixture"),
            })
        };
        assert!(session.accept(1, failure(None)).is_none());
        session.accept(2, failure(Some(5))).unwrap().unwrap();
        assert!(session.rejected_appearance().is_none());
        session.accept(2, failure(None)).unwrap().unwrap();
        assert_eq!(session.rejected_appearance(), Some("note"));
        // A resend would fail, since this session has no process.
        assert!(!session.prepare_appearances(&[("note", "pdf")]).unwrap());
        assert!(session.prepare_appearances(&[]).unwrap());
        assert!(session.rejected_appearance().is_none());
    }

    #[test]
    fn only_the_expected_preview_acknowledgement_enables_its_tiles() {
        let mut session = pending();
        session
            .accept(2, Ok(Reply::Interned("note".into())))
            .unwrap()
            .unwrap();
        assert!(session.prepare_appearances(&[("note", "pdf")]).unwrap());
        let mut session = pending();
        let error = session
            .accept(2, Ok(Reply::Interned("other".into())))
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code, "protocol");
        assert_eq!(session.rejected_appearance(), Some("note"));
    }

    #[test]
    fn session_waker_coalesces_repeated_wakes_and_next_keeps_waiting() {
        let mut session = Session::from_replies(Vec::new());
        let waker = session.waker();
        waker.wake();
        waker.wake();
        waker.wake();
        assert!(session.next_or_wake(Duration::from_secs(5)).is_none());
        // Coalesced into a single wake event, so no stale wake remains queued.
        assert!(session.try_next().is_none());

        // `next()` ignores wake notices and still receives a real reply.
        let sender = session.replies_for_test();
        waker.wake();
        sender.send(ReplyEvent::Reply(1, tile(1))).unwrap();
        let reply = session.next(Duration::from_secs(5)).unwrap().unwrap();
        assert!(matches!(reply, Reply::Tile(t) if t.generation == 1));
    }
}
