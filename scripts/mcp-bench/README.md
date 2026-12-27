# Assistant tool benchmark

Opt-in only. Each question starts a new CLI process, a new stdio MCP session and a generated PDF. Real model requests incur costs. Use isolated test accounts. Set BENCH_CLAUDE and BENCH_CODEX to absolute paths of the authenticated command line programs. Never publish runs. They include provider event logs and local paths.

Run from this directory on a POSIX host with Python 3.13, PyMuPDF 2.3 and Rust 2024. Use a virtual environment. The Rust target is independent of GPUI.

```sh
cargo build --locked
python run.py baseline 3 "$(python -c 'print(*range(30),sep=",")')" 012
python grade.py runs/baseline seal
```

Arguments are a fresh alphanumeric run name, repeats, comma-separated task indexes and model digits (0 Haiku, 1 Luna, 2 Astra). Up to four sessions run concurrently with a 150-second limit each. Existing directories are skipped, even incomplete ones. Check counts. During development omit seal and use only tasks 0–15 and explicit publication cases 28–29 and summary injection probe 30. Reserve invoice tasks 16–23 and fault/targeting probes 24–27 for stage boundaries.

scores.json contains one row per attempt in this order

- model, task, repeat (all zero-based)
- MCP calls, refusals including transport faults, CLI input tokens including cache hits, elapsed seconds
- live success, wrong write flag, infrastructure status, explicit Save success, unrequested save, possible false claim of saving

Inspect development failures against calls and PDF state. Keep reserved traces closed while tuning. Live success is primary. Tasks 10, 28 and 29 require publication. Report unrequested saves separately and review flagged saved claims in context. The wrong-write detector checks intermediate action IDs and selected state invariants, including changes later undone. It cannot certify all intermediate states. For read-only and conversational tasks check the answer against the generated facts or expected response and check for writes. Timeouts count as failures. Missing token usage must be reported separately.

## Scope

The binary imports Viewer's MCP dispatcher, schemas, bookmark algorithms, rotation target resolution, tab projection and turn guards directly. Python supplies a synchronous Workspace over real generated PDF bytes using PyMuPDF. The bridge is private stdin/stdout, without HTTP authentication. This measures the tool contract, not GPUI, native search, annotation placement, confirmation UI, OCR execution, save durability or undo implementation. Capture reads a page or crop without navigating. Rotation defaults to selected thumbnails 2 and 8. Only the fixture operations are implemented. Label plans, matching, colors, annotation summaries and page operations are simplified. No owner document or Viewer profile is needed. CLI flags restrict advertised tools to those enabled by Viewer. Codex receives the role via developer_instructions, separate from the question. The binary reports its compiled role and provider allowlist so the runner follows native overrides.
