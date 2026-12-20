# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- Choose verification depth by fleet pressure and feedback need:
  - Always run a fast local preflight before pushing (`pnpm verify`, or `pnpm verify --no-tests` plus targeted single-crate `cargo check`/`test` when offloading heavy Rust or WASM builds to GitHub Actions).
  - When the local fleet has headroom and you want pre-push local prediction or tight iteration, run targeted `fleet-preland` or `pnpm run prepush` (`fleet-preland --prepush`: merges `origin/main` into a temporary tree, runs classifier-selected Linux, Android on BGK, Windows/unsigned packaging on `bgk-win11`, and macOS-only lanes with receipt reuse).
  - When the fleet is saturated (`admit_heavy: false`, busy `bgk-win11`, or fleet heavy pause) or you need missing toolchains (`win-arm64`, `linux-arm64`) or prebuilt artifacts (`evb-viewer-next` for BGK/`bgk-win11`, Android APKs), skip `pnpm run prepush` and use `pnpm run ci:offload` (`.github/workflows/offload.yml`, strictly EVB Viewer SDLC lanes on pushed topic branches, read-only caches, conservative Pro offload ceiling of <= 20/40 total jobs and <= 2/5 macOS jobs) or open a ready-for-review PR for full `CI` gating (draft PRs intentionally skip `CI`).
  - Keep microbenchmarks, BGK GPU/Vulkan X11 probes (`bgk-visible-run`), hidden real-app visual proofs, clean Win10 smoke, and private fixtures strictly on the local fleet. Never use GitHub Actions for non-EVB-Viewer compute, private-repo work, or interactive shells.
  Automated checks enforce architecture boundaries, TypeScript invariants, Vue invariants, tokens, icon registration, locale parity, and publication policy.
- In TypeScript code, validate external/JSON/IPC/storage inputs with Valibot instead of hand-written `x is T` guards or `as` casts, terminate discriminated-union `switch` statements with `assertNever()`, and use `as const satisfies` with `readonly` fields for static config tables.
- Engine protocol types generated from Rust and validated there are exempt from the TypeScript Valibot rule.
- In Vue code, re-read objects through a `reactive()` container after insertion, prefer explicit `watch()` sources over `watchEffect()` around mutating helpers, bind composable/async waits and timers to `onScopeDispose`, and key `v-for` on stable IDs rather than translated strings.
- Prioritize OCR quality and robustness.
- Native desktop code lives in `desktop/` and follows `docs/gpui-migration.md`.
