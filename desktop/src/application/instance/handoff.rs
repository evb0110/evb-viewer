//! The final Next uses a separate, versioned exchange on the activation socket.
//! A probe never writes. Only a request for this usable Stable can arm a receipt.
use super::*;
use crate::{
    application::{Workspace, file_url, shutdown, submit_with, update},
    workspace::session,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Peer {
    pub id: String,
    pub version: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Phase {
    Starting,
    Postponed,
    Ready,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Status {
    pub owner: Peer,
    pub phase: Phase,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Batch {
    id: String,
    urls: Vec<String>,
    combine: bool,
}

#[derive(Serialize, Deserialize)]
enum Message {
    Probe,
    Confirm(Peer),
    Deliver {
        owner: Peer,
        batch: Batch,
        expires: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Refusal {
    Limit,
    Invalid,
    Closing,
    Window,
    Expired,
    Unavailable,
}

type Answer = Result<(), Refusal>;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn read<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> io::Result<T> {
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > LIMIT {
        return Err(fsio::invalid("oversized handover"));
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn write(stream: &mut UnixStream, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > LIMIT {
        return Err(fsio::invalid("oversized handover"));
    }
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)
}

impl Peer {
    fn receipt(&self) -> String {
        format!("{} {}", self.id, self.version)
    }
}

pub(super) struct Server {
    pub owner: Peer,
    pub claim: PathBuf,
    pub phase: Arc<OnceLock<Phase>>,
}

impl Server {
    pub(super) fn receive(
        self: &Arc<Self>,
        mut stream: UnixStream,
        sender: &UnboundedSender<Activation>,
    ) -> io::Result<()> {
        let server = self.clone();
        let sender = sender.clone();
        // Neither waiting for the foreground nor syncing the receipt stalls
        // ordinary activations. Storage itself can outlast the socket deadline.
        thread::Builder::new()
            .name("evb-handover".into())
            .spawn(move || {
                let _ = server.answer(&mut stream, &sender);
            })?;
        Ok(())
    }

    fn answer(
        &self,
        stream: &mut UnixStream,
        sender: &UnboundedSender<Activation>,
    ) -> io::Result<()> {
        let request = read::<Message>(stream)?;
        let phase = self.phase.get().copied().unwrap_or(Phase::Starting);
        let active = |peer: &Peer| {
            peer == &self.owner
                && phase == Phase::Ready
                && fs::read_to_string(&self.claim).is_ok_and(|id| id == peer.id)
        };
        match request {
            Message::Probe => write(
                stream,
                &Status {
                    owner: self.owner.clone(),
                    phase,
                },
            ),
            Message::Confirm(peer) => {
                let confirmed = active(&peer)
                    && fsio::write_private(
                        &self.claim.with_file_name("native-usable"),
                        peer.receipt().as_bytes(),
                    )
                    .is_ok();
                write(stream, &confirmed)
            }
            Message::Deliver {
                owner,
                batch,
                expires,
            } => {
                if !active(&owner) {
                    return write(stream, &Answer::Err(Refusal::Unavailable));
                }
                let until = Instant::now()
                    + Duration::from_millis(expires.saturating_sub(now())).min(COMBINE_TIMEOUT);
                let (reply, answer) = mpsc::channel();
                let inputs = batch.prepare();
                let request = Request {
                    id: batch.id,
                    until,
                    inputs,
                    reply,
                };
                sender
                    .unbounded_send(Activation::Handoff(request))
                    .map_err(io::Error::other)?;
                let result = answer
                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                    .map_err(io::Error::other)?;
                write(stream, &result)
            }
        }
    }
}

enum Inputs {
    Open(Vec<PathBuf>),
    Combine(Vec<(PathBuf, u64)>),
}

impl Batch {
    fn prepare(&self) -> Result<Inputs, Refusal> {
        if self.id.len() != 32 || !self.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Refusal::Invalid);
        }
        if self.urls.len() > MAX_FILES {
            return Err(Refusal::Limit);
        }
        let paths = self
            .urls
            .iter()
            .map(|url| file_url(url).ok_or(Refusal::Invalid));
        if !self.combine {
            return Ok(Inputs::Open(paths.collect::<Result<_, _>>()?));
        }
        if self.urls.is_empty() {
            return Err(Refusal::Invalid);
        }
        let files = paths
            .map(|path| {
                let path = path?;
                let size =
                    crate::viewport::Viewer::combine_file_size(&path).ok_or(Refusal::Invalid)?;
                Ok((path, size))
            })
            .collect::<Result<_, _>>()?;
        Ok(Inputs::Combine(files))
    }
}

pub(in crate::application) struct Request {
    id: String,
    until: Instant,
    inputs: Result<Inputs, Refusal>,
    reply: mpsc::Sender<Answer>,
}

impl Request {
    pub(in crate::application) fn admit(self, cx: &mut gpui::App) -> Answer {
        // Only an admission survives the attempt. A lost refusal must not
        // prevent the same request from succeeding once the obstruction clears.
        let answer = if cx.global::<Workspace>().admitted.contains(&self.id) {
            Ok(())
        } else if shutdown::system_exiting() || session::is_quitting(cx) || !update::accepting(cx) {
            Err(Refusal::Closing)
        } else if Instant::now() >= self.until {
            Err(Refusal::Expired)
        } else {
            let answer = self.inputs.and_then(|inputs| {
                if session::front(cx).is_none() {
                    return Err(Refusal::Window);
                }
                match inputs {
                    Inputs::Open(paths) => submit_with(paths, None, false, None, cx)
                        .then_some(())
                        .ok_or(Refusal::Limit),
                    Inputs::Combine(files) => {
                        update::interrupt_install(cx);
                        session::admit_combine(files, cx)
                            .then_some(())
                            .ok_or(Refusal::Window)
                    }
                }
            });
            if answer.is_ok() {
                let admitted = &mut cx.global_mut::<Workspace>().admitted;
                if admitted.len() == MAX_FILES {
                    admitted.pop_front();
                }
                admitted.push_back(self.id);
            }
            answer
        };
        let _ = self.reply.send(answer);
        answer
    }
}

#[cfg(test)]
mod client;
#[cfg(test)]
pub(crate) use client::probe;
