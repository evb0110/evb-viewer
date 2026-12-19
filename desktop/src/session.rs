//! One open document (O3, D09): the revision it was opened at and the
//! `evb-engine view` process serving it. Cancelling work in flight kills that
//! process and starts a fresh one at the same revision. A reply from an
//! earlier process or for an older view generation never reaches the caller.
use crate::engine::{ComponentGrant, Error, Reply, Request, ViewProcess};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::mpsc,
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
    // The pilot admits one FreeText command. Never send its PDF once per tile.
    appearance: Option<Intern>,
    sender: mpsc::Sender<(u64, Result<Reply, Error>)>,
    /// Absent once a caller has taken the stream to wait on it elsewhere.
    replies: Option<mpsc::Receiver<(u64, Result<Reply, Error>)>>,
}

enum Intern {
    Pending(String),
    Ready(String),
}

impl Session {
    pub fn open(path: PathBuf, revision: String) -> Result<Self, Error> {
        let (sender, replies) = mpsc::channel();
        let mut session = Self {
            path,
            revision,
            components: Vec::new(),
            process: None,
            epoch: 0,
            generation: 0,
            appearance: None,
            sender,
            replies: Some(replies),
        };
        session.start()?;
        Ok(session)
    }

    fn start(&mut self) -> Result<(), Error> {
        self.epoch += 1;
        let process = ViewProcess::spawn(self.sender.clone(), self.epoch)?;
        self.process = Some(process);
        self.send_open()
    }

    fn send_open(&mut self) -> Result<(), Error> {
        self.appearance = None;
        let request = Request::Open {
            path: self.path.clone(),
            revision: self.revision.clone(),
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

    pub fn render(&mut self, tile: TileRequest) -> Result<(), Error> {
        let request = Request::Render {
            generation: tile.generation,
            page: tile.page,
            matrix: tile.matrix,
            width: tile.width,
            height: tile.height,
            // The viewport paints pages on white.
            opaque: true,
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

    /// Asks the open DjVu document one `djvu-read` task.
    pub fn read_djvu(&mut self, generation: u64, task: Value) -> Result<(), Error> {
        self.send(generation, &Request::DjvuRead { generation, task })
    }

    /// Drops what the engine retains for this document.
    pub fn release(&mut self) -> Result<(), Error> {
        self.send(self.generation, &Request::Release)?;
        self.appearance = None;
        Ok(())
    }

    /// Return false while waiting for the engine to confirm the new PDF.
    /// An undo or a new draft may supersede it before its acknowledgement.
    pub fn prepare_appearance(&mut self, next: Option<(&str, &str)>) -> Result<bool, Error> {
        match &self.appearance {
            Some(Intern::Pending(_)) => return Ok(false),
            Some(Intern::Ready(old)) if next.is_some_and(|(digest, _)| digest == old) => {
                return Ok(true);
            }
            Some(Intern::Ready(_)) => self.release()?,
            None => {}
        }
        let Some((digest, document)) = next else {
            return Ok(true);
        };
        self.send(
            self.generation,
            &Request::Intern {
                digest: digest.to_owned(),
                document: document.to_owned(),
            },
        )?;
        self.appearance = Some(Intern::Pending(digest.to_owned()));
        Ok(false)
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

    /// Waits up to `timeout` for the next reply the session still wants. An
    /// error means the process ended or broke the protocol, and it is gone.
    pub fn next(&mut self, timeout: Duration) -> Option<Result<Reply, Error>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (epoch, reply) = self.replies.as_ref()?.recv_timeout(left).ok()?;
            if let Some(reply) = self.accept(epoch, reply) {
                return Some(reply);
            }
        }
    }

    /// Hands the raw reply stream to a caller that waits on it off the UI
    /// thread and passes each reply back through `accept`. `next` returns
    /// nothing afterwards.
    pub fn take_replies(&mut self) -> Option<mpsc::Receiver<(u64, Result<Reply, Error>)>> {
        self.replies.take()
    }

    /// Filters one raw reply: `None` when the session no longer wants it.
    /// An error means the process ended or broke the protocol, and it is gone.
    pub fn accept(
        &mut self,
        epoch: u64,
        reply: Result<Reply, Error>,
    ) -> Option<Result<Reply, Error>> {
        if !wanted(self.epoch, self.generation, epoch, &reply) {
            return None;
        }
        if let Ok(Reply::Interned(digest)) = &reply {
            match &self.appearance {
                Some(Intern::Pending(expected)) if expected == digest => {
                    self.appearance = Some(Intern::Ready(digest.clone()));
                }
                _ => {
                    return Some(Err(Error::new(
                        "protocol",
                        "Unexpected appearance acknowledgement",
                    )));
                }
            }
        } else if matches!(
            &reply,
            Ok(Reply::Failed {
                generation: None,
                ..
            })
        ) && matches!(self.appearance, Some(Intern::Pending(_)))
        {
            self.appearance = None;
        }
        if reply.is_err()
            && let Some(process) = self.process.take()
        {
            let _ = process.kill();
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
            Ok(Reply::Tile(tile)) => tile.generation >= generation,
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
}
