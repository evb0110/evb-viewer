# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- Run `pnpm run prepush` (`fleet-preland --prepush`) before pushing when you want a full local prediction of hosted `gates_ok` across fleet hosts (it merges `origin/main` into a temporary tree, runs every classifier-selected Linux, Android on BGK, Windows/unsigned packaging on `bgk-win11`, and macOS-only lane, reuses passing receipts for unchanged trees, and reports hosted job coverage). For fast local iteration before that, run `pnpm verify` and check its output for scan-cleanup oracles and Mac/Windows host gates; use `fleet-preland` to reproduce any hosted failure before pushing a fix.
  Automated checks enforce architecture boundaries, TypeScript invariants, Vue invariants, tokens, icon registration, locale parity, and publication policy.
- In TypeScript code, validate external/JSON/IPC/storage inputs with Valibot instead of hand-written `x is T` guards or `as` casts, terminate discriminated-union `switch` statements with `assertNever()`, and use `as const satisfies` with `readonly` fields for static config tables.
- Engine protocol types generated from Rust and validated there are exempt from the TypeScript Valibot rule.
- In Vue code, re-read objects through a `reactive()` container after insertion, prefer explicit `watch()` sources over `watchEffect()` around mutating helpers, bind composable/async waits and timers to `onScopeDispose`, and key `v-for` on stable IDs rather than translated strings.
- Prioritize OCR quality and robustness.
- Native desktop code lives in `desktop/` and follows `docs/gpui-migration.md`.
