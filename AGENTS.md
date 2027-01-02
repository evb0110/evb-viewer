# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- When investigating a native Viewer incident or reviewing interaction history for recurring problems,
  follow [native interaction triage](docs/native-interaction-triage.md). Check existing logs on the
  affected account before reproducing when the task allows it. Keep raw history local.
- Hosted `CI` (`gates_ok`) is the merge gate:
  - Before pushing, run a quick format and compile check for the files you changed (`pnpm verify` is no longer required before a push).
  - Push ready-for-review PRs and let hosted `CI` (`gates_ok`, including Linux desktop engine tests in parallel) gate merges with auto-merge (draft PRs skip `CI`). Never hold a tool call open for CI; in T3, call `watch_pull_request` and end the turn.
  - Push to `main` runs Linux lanes, Linux engine tests and, after a web change, the strict build and browser tests (they turn the run red, not `gates_ok`). macOS, Windows, Windows engine, and Android run once a day (daily `ci.yml`) and on Stable candidates (`workflow_dispatch`).
  - Do not use `full-ci` for repairs; reserve `full-ci` for changes to the engine's file writing, the updater, or packaging. A PR's `gates_ok` is never a release verdict (`scripts/ci/lanes.ts`, `docs/release-channels.md`).
  - Use `pnpm run ci:offload` (`.github/workflows/offload.yml`, <= 20/40 total jobs, <= 2/5 macOS jobs) only for missing toolchains (`win-arm64`, `linux-arm64`) or prebuilt release/test artifacts. Keep benchmarks, visual proofs, and private fixtures on the local fleet.
- In TypeScript code, validate external/JSON/IPC/storage inputs with Valibot instead of hand-written `x is T` guards or `as` casts, terminate discriminated-union `switch` statements with `assertNever()`, and use `as const satisfies` with `readonly` fields for static config tables.
- Engine protocol types generated from Rust and validated there are exempt from the TypeScript Valibot rule.
- In Vue code, re-read objects through a `reactive()` container after insertion, prefer explicit `watch()` sources over `watchEffect()` around mutating helpers, bind composable/async waits and timers to `onScopeDispose`, and key `v-for` on stable IDs rather than translated strings.
- Prioritize OCR quality and robustness.
- No change may make opening, page turning, scrolling, zoom, drawing, search or saving slower. Show release-build times before and after (median and worst, also with all cores loaded).
- Do not add a fixed byte or item limit where the work can run in parts or be sized from the computer's memory; keep fixed limits only for harmful files.
- Native desktop code lives in `desktop/` and follows `docs/gpui-migration.md`.
  Before adding state, a control or an operation there, find its owner in `desktop/ARCHITECTURE.md` and use it.
  For [local desktop checks](docs/gpui-migration.md#local-desktop-checks), run Cargo from `desktop/` and select the affected package and target.
  Group related test names in one invocation and confirm each ran. Size the booking from a comparable peak before retrying a memory kill.
- Run release tooling from an up-to-date `origin/main` checkout, and follow the two-phase release freeze (`APP MERGES OK` / `FREEZE OVER` + `--assert-no-live-release-in-flight`; hold `.github/` merges while a live `release.yml` run is active, ending when the Next draft is ready) (`docs/release-channels.md`; `scripts/release/cut-next.mjs`, `tests/unit/scripts/releasePolicy.test.ts`).
- Any script run from a sparse checkout or helper archive must ship every relative module it imports (`tests/unit/scripts/workflowSubsetClosure.test.ts`, `tests/unit/scripts/releasePolicy.test.ts`; details in `docs/release-channels.md`).
