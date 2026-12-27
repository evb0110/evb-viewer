//! The final Next uses a separate, versioned exchange on the activation socket.
//! A probe never writes. Only a request for this usable Stable can arm a receipt.
use super::*;
use crate::{
    application::{shutdown, submit_with, update},
    workspace::session,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, OnceLock},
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
    #[serde(rename = "urls", with = "files")]
    paths: Vec<PathBuf>,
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
    // Only the foreground records admissions. Workers can replay one
    // without touching files or waiting for a foreground turn.
    pub(super) admitted: Mutex<VecDeque<String>>,
}

impl Server {
    fn admissions(&self) -> MutexGuard<'_, VecDeque<String>> {
        self.admitted.lock().unwrap_or_else(|err| err.into_inner())
    }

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
        self: &Arc<Self>,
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
        let ask = |action, until: Instant| {
            let (reply, answer) = mpsc::channel();
            sender
                .unbounded_send(Activation::Handoff(Request {
                    action,
                    until,
                    reply,
                }))
                .map_err(io::Error::other)?;
            answer
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .map_err(io::Error::other)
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
                    && ask(Action::Confirm, Instant::now() + TIMEOUT)?.is_ok()
                    && active(&peer)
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
                if self.admissions().contains(&batch.id) {
                    return write(stream, &Answer::Ok(()));
                }
                let until = Instant::now()
                    + Duration::from_millis(expires.saturating_sub(now())).min(COMBINE_TIMEOUT);
                let inputs = batch.prepare();
                let result = ask(
                    Action::Deliver {
                        server: self.clone(),
                        id: batch.id,
                        inputs,
                    },
                    until,
                )?;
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
        if self.paths.len() > MAX_FILES {
            return Err(Refusal::Limit);
        }
        if !self.combine {
            return Ok(Inputs::Open(self.paths.clone()));
        }
        if self.paths.is_empty() {
            return Err(Refusal::Invalid);
        }
        let files = self
            .paths
            .iter()
            .map(|path| {
                let size =
                    crate::viewport::Viewer::combine_file_size(path).ok_or(Refusal::Invalid)?;
                Ok((path.clone(), size))
            })
            .collect::<Result<_, _>>()?;
        Ok(Inputs::Combine(files))
    }
}

enum Action {
    Confirm,
    Deliver {
        server: Arc<Server>,
        id: String,
        inputs: Result<Inputs, Refusal>,
    },
}

pub(crate) struct Request {
    action: Action,
    until: Instant,
    reply: mpsc::Sender<Answer>,
}

impl Request {
    pub(in crate::application) fn admit(self, cx: &mut gpui::App) -> Answer {
        let answer = self.action.decide(self.until, cx);
        let _ = self.reply.send(answer);
        answer
    }
}

impl Action {
    fn decide(self, until: Instant, cx: &mut gpui::App) -> Answer {
        // Two deliveries can race through preparation. A prior admission
        // still wins even when this attempt expired or the window closed.
        if let Self::Deliver { server, id, .. } = &self
            && server.admissions().contains(id)
        {
            return Ok(());
        }
        if crate::application::is_startup_stopping(cx) {
            return Err(Refusal::Closing);
        }
        if !cx.has_global::<session::Session>() || !crate::application::is_startup_ready(cx) {
            return Err(Refusal::Unavailable);
        }
        if shutdown::system_exiting() || session::is_quitting(cx) || !update::accepting(cx) {
            return Err(Refusal::Closing);
        }
        if Instant::now() >= until {
            return Err(Refusal::Expired);
        }
        if session::front(cx).is_none_or(|window| window.read(cx).is_err()) {
            return Err(Refusal::Window);
        }
        let Self::Deliver { server, id, inputs } = self else {
            return Ok(());
        };
        match inputs? {
            Inputs::Open(paths) => submit_with(paths, None, false, None, true, cx)
                .then_some(())
                .ok_or(Refusal::Limit)?,
            Inputs::Combine(files) => {
                update::interrupt_install(cx);
                session::admit_combine(files, cx)
                    .then_some(())
                    .ok_or(Refusal::Window)?;
            }
        }
        let mut admitted = server.admissions();
        if admitted.len() == MAX_FILES {
            admitted.pop_front();
        }
        admitted.push_back(id);
        Ok(())
    }
}

#[cfg(test)]
mod client;
#[cfg(test)]
pub(crate) use client::probe;

#[cfg(all(test, windows))]
#[test]
fn released_client_localhost_urls_remain_unc_in_handover() {
    let path = PathBuf::from(r"\\localhost\share\Мои файлы\100% #1.pdf");
    let url = url::Url::from_file_path(&path).unwrap();
    let old = serde_json::json!({"id":"a".repeat(32), "urls":[url.as_str()], "combine":false});
    let batch: Batch = serde_json::from_value(old).unwrap();
    let Inputs::Open(paths) = batch.prepare().unwrap() else {
        panic!("expected files")
    };
    assert_eq!(paths, [path]);
    assert!(crate::application::file_url(url.as_str()).is_none());
}

#[cfg(test)]
#[gpui::test]
fn handoff_refuses_before_ready_and_while_stopping(cx: &mut gpui::TestAppContext) {
    use crate::application::{StartupPhase, install_test_workspace, set_startup_phase_for_test};

    cx.update(install_test_workspace);
    let until = Instant::now() + Duration::from_secs(5);
    for (phase, expected) in [
        (StartupPhase::Checking(false), Refusal::Unavailable),
        (StartupPhase::SessionInstalled, Refusal::Unavailable),
        (StartupPhase::Failed("err".into()), Refusal::Unavailable),
        (StartupPhase::Stopping, Refusal::Closing),
    ] {
        cx.update(|cx| {
            set_startup_phase_for_test(phase, cx);
            assert_eq!(Action::Confirm.decide(until, cx), Err(expected));
        });
    }
}
