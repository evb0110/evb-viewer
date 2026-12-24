//! The child-only stack size that Linux cannot map makes thread creation fail
//! without consuming the machine's memory or changing another process's limit.
#![cfg(all(target_os = "linux", target_pointer_width = "64"))]

use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn proxy(input: &str, refuse: bool) -> Vec<Value> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_evb-viewer-next"));
    command
        .arg("--mcp-proxy")
        .env_clear()
        // An ordinary error that needs no server or network.
        .env("EVB_MCP_URL", "invalid")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if refuse {
        command.env("RUST_MIN_STACK", (1_u64 << 60).to_string());
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn error(reply: &Value, id: Value, code: i64) {
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], id);
    assert_eq!(reply["error"]["code"], code);
    assert!(reply.get("result").is_none(), "{reply}");
}

#[test]
fn proxy_answers_each_request_when_it_cannot_start_a_thread() {
    for refuse in [false, true] {
        let replies = proxy(
            concat!(
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
                "[{\"jsonrpc\":\"2.0\",\"id\":\"two\",\"method\":\"ping\"},",
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"},",
                "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}]\n",
            ),
            refuse,
        );
        assert_eq!(replies.len(), 2);
        let singleton = replies.iter().find(|reply| reply.is_object()).unwrap();
        let batch = replies.iter().find_map(Value::as_array).unwrap();
        assert_eq!(batch.len(), 2);
        for (reply, id) in [
            (singleton, json!(1)),
            (&batch[0], json!("two")),
            (&batch[1], json!(3)),
        ] {
            error(reply, id, -32603);
            let message = reply["error"]["message"].as_str().unwrap().to_lowercase();
            assert!(
                message.contains(if refuse { "thread" } else { "relative url" }),
                "{reply}"
            );
        }
    }
}

#[test]
fn refused_frames_keep_invalid_requests_and_batch_boundaries() {
    let oversized = json!(
        (0..33)
            .map(|id| json!({"method":"ping","id":id}))
            .collect::<Vec<_>>()
    );
    let input = format!(
        concat!(
            "{{\"jsonrpc\":\"2.0\",\"id\":4}}\n",
            "[9,[],{{\"method\":\"ping\",\"id\":5}},{{\"method\":\"ping\"}}]\n",
            "{{bad json\n[]\n{}\n",
            "{{\"method\":\"ping\",\"id\":null}}\n",
        ),
        oversized
    );
    let replies = proxy(&input, true);
    assert_eq!(replies.len(), 5);
    error(&replies[0], json!(4), -32600);
    let batch = replies[1].as_array().unwrap();
    assert_eq!(batch.len(), 3);
    error(&batch[0], Value::Null, -32600);
    error(&batch[1], Value::Null, -32600);
    error(&batch[2], json!(5), -32603);
    error(&replies[2], Value::Null, -32700);
    error(&replies[3], Value::Null, -32600);
    error(&replies[4], Value::Null, -32603);
}

#[test]
fn refused_content_length_frame_stays_one_batch() {
    let body = r#"[{"jsonrpc":"2.0","id":6,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"}]"#;
    let input = format!("Content-Length: {}\r\n\r\n{body}", body.len());
    let replies = proxy(&input, true);
    assert_eq!(replies.len(), 1);
    let batch = replies[0].as_array().unwrap();
    assert_eq!(batch.len(), 1);
    error(&batch[0], json!(6), -32603);
}
