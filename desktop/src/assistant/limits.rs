//! Single owner of assistant and MCP tool timeouts and transport size limits.
//!
//! Keeping every timeout and payload bound here prevents outer transports
//! (Codex, Pi, stdio proxy, HTTP server, bridge) from timing out or rejecting a
//! slow Save, long OCR run, or large valid MCP request/response that the
//! document workspace still permits.

use std::time::Duration;

/// Synchronous UI-thread dispatch step (enqueueing a job or reading a snapshot).
pub const JOB_DISPATCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Reading a single engine page reply or reading one HTTP request off loopback.
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Full-page or region image capture for the assistant.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(90);
/// Page operations, exports, and format conversions started via the assistant.
pub const PAGE_OP_TIMEOUT: Duration = Duration::from_secs(600);
/// Extract to New PDF: the longest wait for its worker, and time for the file dialog and the answer.
pub const EXTRACTION_TIMEOUT: Duration =
    crate::workspace::document::EXTRACTION_WAIT.saturating_add(PAGE_OP_TIMEOUT);
/// Save completion wait (shared by both `viewport::agent::jobs` and `assistant::bridge`).
pub const SAVE_TIMEOUT: Duration = Duration::from_secs(600);
/// Long-running OCR job started via the assistant (4 hours).
pub const OCR_TIMEOUT: Duration = Duration::from_secs(4 * 3600);

/// Outer MCP tool-call timeout used by Codex, Pi, and the stdio proxy.
/// Measured from the request, not the start of the document job. Expiry
/// ends the reply wait without deciding whether the operation completed.
pub const TOOL_CALL_TIMEOUT: Duration = OCR_TIMEOUT;
pub const TOOL_TIMEOUT_SECONDS: u32 = TOOL_CALL_TIMEOUT.as_secs() as u32;
pub const TOOL_CALL_TIMEOUT_MS: u64 = TOOL_CALL_TIMEOUT.as_millis() as u64;

/// Maximum loopback HTTP JSON-RPC request body accepted by the MCP server (16 MiB).
/// Fits large batch writes such as `bookmarks.apply` up to 5,000 items.
pub const MAX_HTTP_BODY: usize = 16 << 20;

/// Maximum MCP response / stdio message size (64 MiB), matching `engine::MAX_REPLY_BYTES`.
/// Fits the largest answer the server really sends (50 pages x 30,000 escaped chars,
/// full-page PNG captures, 10,000 annotations, or 5,000 bookmarks).
pub const MAX_MESSAGE_BYTES: usize = 64 << 20;

/// Maximum single stdout JSON line read from a provider CLI (64 MiB).
/// Matches `MAX_MESSAGE_BYTES` so echoing any MCP tool answer never kills the stream.
pub const MAX_PROVIDER_LINE: usize = MAX_MESSAGE_BYTES;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{http, mcp, process, providers::codex};

    #[test]
    fn outer_tool_timeout_covers_every_assistant_job_and_matches_codex_and_pi() {
        assert!(TOOL_CALL_TIMEOUT >= OCR_TIMEOUT);
        assert!(TOOL_CALL_TIMEOUT >= SAVE_TIMEOUT);
        assert!(TOOL_CALL_TIMEOUT >= PAGE_OP_TIMEOUT);
        assert!(TOOL_CALL_TIMEOUT >= EXTRACTION_TIMEOUT);
        assert!(TOOL_CALL_TIMEOUT >= CAPTURE_TIMEOUT);
        assert!(SAVE_TIMEOUT >= Duration::from_secs(600));

        let codex_args = codex::isolation_args("http://127.0.0.1:12345", &[], &[]);
        let expected_codex = format!("tool_timeout_sec={TOOL_TIMEOUT_SECONDS}");
        assert!(
            codex_args.iter().any(|arg| arg.contains(&expected_codex)),
            "Codex isolation args must use limits::TOOL_TIMEOUT_SECONDS ({expected_codex})"
        );

        let pi_ext = &mcp::contract().pi_extension;
        assert!(
            pi_ext.contains("const DEFAULT_TOOL_CALL_TIMEOUT_MS = 120_000;"),
            "Pi extension must keep Stable's 120s default timeout"
        );
        assert!(
            pi_ext.contains("const TOOL_TIMEOUT_ENV = 'EVB_MCP_TOOL_TIMEOUT_MS';"),
            "Pi extension must read Next's EVB_MCP_TOOL_TIMEOUT_MS override"
        );
        assert_eq!(TOOL_CALL_TIMEOUT_MS, 14_400_000);
    }

    #[test]
    fn transport_size_limits_fit_largest_real_requests_and_answers() {
        const {
            assert!(MAX_PROVIDER_LINE >= MAX_MESSAGE_BYTES);
            assert!(MAX_MESSAGE_BYTES >= MAX_HTTP_BODY);
        }
        assert_eq!(http::MAX_BODY, MAX_HTTP_BODY);
        assert_eq!(process::MAX_LINE, MAX_PROVIDER_LINE);

        // Worst-case 50-page read at 30,000 chars/page with 6-byte JSON escapes (~9 MB) fits cleanly.
        let worst_read_pages = 50usize * 30_000 * 6;
        assert!(
            MAX_MESSAGE_BYTES > worst_read_pages * 2,
            "MAX_MESSAGE_BYTES must comfortably fit worst-case 50-page text responses"
        );
        // Worst-case 5,000-bookmark apply request (~3 MB) fits comfortably inside MAX_HTTP_BODY.
        let worst_bookmarks_apply = 5_000usize * 600;
        assert!(
            MAX_HTTP_BODY > worst_bookmarks_apply * 2,
            "MAX_HTTP_BODY must comfortably fit 5,000-bookmark apply payloads"
        );
    }
}
