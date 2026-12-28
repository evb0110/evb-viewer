# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- When investigating a native Viewer incident or reviewing interaction history for recurring problems,
  follow [native interaction triage](docs/native-interaction-triage.md). Check existing logs on the
  affected account before reproducing when the task allows it. Keep raw history local.
- Hosted `CI` (`gates_ok`) is the default merge gate; keep local verification fast and targeted:
  - Always run the fast local preflight `pnpm verify` before pushing: it scopes linting, formatting, typechecking, unit tests, and `--cargo-profile test-fast` Rust checks to changed areas, caches `fixture-codec` across worktrees, and leaves heavy WASM/browser/Electron/Windows/Android lanes to hosted `CI`. Pass `--full` for exhaustive local verification or `--no-tests` for lint/typecheck-only runs.
  - Push ready-for-review PRs and let hosted `CI` (`gates_ok`) gate merges with auto-merge enabled (draft PRs intentionally skip `CI`).
  - Never hold a tool call open for hosted `CI`. In T3, call `watch_pull_request` and end the turn; it wakes you on a failure, a pass or a merge. This replaces `ci-wait`, `gh run watch`, `gh pr checks --watch` and `sleep` loops for pull requests.
  - Collect small fixes on a draft batch PR and test each one locally. Run full `CI`, the platform breakpoint and the signed drill once per finished batch, not per fix, and let a running `CI` finish instead of restarting it for a small push.
  - Reserve `pnpm run prepush` (`fleet-preland --prepush`, running wave-parallel Linux/Android/Windows/macOS lanes with receipt reuse) for explicit pre-push local reproduction or debugging; skip it by default before pushing.
  - Use `pnpm run ci:offload` (`.github/workflows/offload.yml`, strictly EVB Viewer SDLC lanes on pushed topic branches, read-only caches, conservative Pro offload ceiling of <= 20/40 total jobs and <= 2/5 macOS jobs) when you need missing toolchains (`win-arm64`, `linux-arm64`) or prebuilt artifacts (`evb-viewer-next` for BGK/`bgk-win11`, Android APKs).
  - For Linux desktop builds and tests, `boat-evb 1|2 <pushed sha> -- cargo test ...` runs in one of two boat cloud sandboxes with a warm build cache (installed on the Mac, BGK, Kubuntu and the VPS; `boat limits` shows the hours left, docs at https://docs.boat.dev/llms.txt). Send only public repository content, never secrets, logins or private files, and do not create sandboxes or change the plan.
  - Keep microbenchmarks, BGK GPU/Vulkan X11 probes (`bgk-visible-run`), hidden real-app visual proofs, clean Win10 smoke, and private fixtures strictly on the local fleet. Never use GitHub Actions for non-EVB-Viewer compute, private-repo work, or interactive shells.
  Automated checks enforce architecture boundaries, TypeScript invariants, Vue invariants, tokens, icon registration, locale parity, and publication policy.
- In TypeScript code, validate external/JSON/IPC/storage inputs with Valibot instead of hand-written `x is T` guards or `as` casts, terminate discriminated-union `switch` statements with `assertNever()`, and use `as const satisfies` with `readonly` fields for static config tables.
- Engine protocol types generated from Rust and validated there are exempt from the TypeScript Valibot rule.
- In Vue code, re-read objects through a `reactive()` container after insertion, prefer explicit `watch()` sources over `watchEffect()` around mutating helpers, bind composable/async waits and timers to `onScopeDispose`, and key `v-for` on stable IDs rather than translated strings.
- Prioritize OCR quality and robustness.
- No change may make opening, page turning, scrolling, zoom, drawing, search or saving slower. Show release-build times before and after (median and worst, also with all cores loaded).
- Native desktop code lives in `desktop/` and follows `docs/gpui-migration.md`.
  Before adding state, a control or an operation there, find its owner in `desktop/ARCHITECTURE.md` and use it.
- Run release tooling from an up-to-date `origin/main` checkout, and follow the two-phase release freeze (`APP MERGES OK` / `FREEZE OVER` + `--assert-no-live-release-in-flight`; hold `.github/` merges while a live `release.yml` run is active, ending when the Next draft is ready) (`docs/release-channels.md`; `scripts/release/cut-next.mjs`, `tests/unit/scripts/releasePolicy.test.ts`).
- A pull request merges on the small gate; the lanes marked `afterMerge` run on every push to `main`, and a red `main` run starts the repair agent. Label a risky PR `full-ci` before its last push to run the complete set first. A PR's `gates_ok` is never a release verdict (`scripts/ci/lanes.ts`, `tests/unit/scripts/changedAreaClassifier.test.ts`, `tests/unit/scripts/waitForExactShaCi.test.ts`; details in `docs/release-channels.md`).
- Any script run from a sparse checkout or helper archive must ship every relative module it imports (`tests/unit/scripts/workflowSubsetClosure.test.ts`, `tests/unit/scripts/releasePolicy.test.ts`; details in `docs/release-channels.md`).
