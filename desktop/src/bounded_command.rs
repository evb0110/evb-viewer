//! Runs a short helper program and always ends within a time limit, also when the program hangs
//! or leaves a child behind that keeps its output open.

use std::{
    io::{self, Read},
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// Time for the last output of a program that ended just before its limit.
const OUTPUT_GRACE: Duration = Duration::from_millis(200);

/// Reads one pipe to its end on its own thread, which nothing waits for after the limit.
fn read(pipe: Option<impl Read + Send + 'static>) -> io::Result<mpsc::Receiver<Vec<u8>>> {
    let (send, receive) = mpsc::channel();
    crate::worker::builder("evb-pipe").spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = send.send(bytes);
    })?;
    Ok(receive)
}

/// Ends the program without waiting for it.
pub(crate) fn stop(mut child: Child) {
    let _ = child.kill();
    crate::worker::run("evb-reap", move |refused| {
        if refused.is_some() {
            let _ = child.try_wait();
        } else {
            let _ = child.wait();
        }
    });
}

/// The output of `command`, or the reason why there is none. Off the UI thread.
pub fn output(command: &mut Command, limit: Duration) -> Result<Output, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let deadline = Instant::now() + limit;
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn {:?}: {error}", command.get_program()))?;
    let program = command.get_program();
    let (Ok(stdout), Ok(stderr)) = (read(child.stdout.take()), read(child.stderr.take())) else {
        stop(child);
        return Err(format!("could not start reading output from {program:?}"));
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                stop(child);
                return Err(format!("{program:?} timed out after {} s", limit.as_secs()));
            }
            Err(error) => {
                stop(child);
                return Err(format!("failed waiting for {program:?}: {error}"));
            }
        }
    };
    let deadline = deadline.max(Instant::now() + OUTPUT_GRACE);
    let collect = |pipe: mpsc::Receiver<Vec<u8>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                format!(
                    "{program:?} ended, but its output stayed open for {} s",
                    limit.as_secs()
                )
            })
    };
    Ok(Output {
        status,
        stdout: collect(stdout)?,
        stderr: collect(stderr)?,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> (Result<Output, String>, Duration) {
        let started = Instant::now();
        let result = output(
            Command::new("sh").args(["-c", script]),
            Duration::from_secs(1),
        );
        (result, started.elapsed())
    }

    #[test]
    fn a_program_that_ends_in_time_gives_its_whole_output() {
        let (result, _) = shell("echo out; echo err >&2; exit 3");
        let output = result.unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
    }

    #[test]
    fn a_child_that_keeps_the_output_open_cannot_hold_up_the_refusal() {
        // The program hangs, and its child outlives it with the same output.
        let (result, took) = shell("sleep 8 & sleep 9");
        assert!(result.unwrap_err().contains("timed out"));
        assert!(took < Duration::from_secs(5), "{took:?}");

        // The program ends, but its child still has the output.
        let (result, took) = shell("sleep 8 & exit 0");
        assert!(result.unwrap_err().contains("output stayed open"));
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
}
