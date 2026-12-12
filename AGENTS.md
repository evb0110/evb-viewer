# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- Run `pnpm run lint`, `pnpm run typecheck`, and the affected Vitest projects printed by `node scripts/ci/classify-changed-areas.mjs --local-preland` before pushing.
  Also check `--local-preland` for scan-cleanup oracles and Mac/Windows host gates; let the hosted `land` matrix gate Linux browser and Electron E2E lanes, and use `fleet-preland` to reproduce any hosted failure before pushing a fix.
  Automated checks enforce architecture boundaries, TypeScript invariants, Vue invariants, tokens, icon registration, locale parity, and publication policy.
- In TypeScript code, validate external/JSON/IPC/storage inputs with Valibot instead of hand-written `x is T` guards or `as` casts, terminate discriminated-union `switch` statements with `assertNever()`, and use `as const satisfies` with `readonly` fields for static config tables.
- In Vue code, re-read objects through a `reactive()` container after insertion, prefer explicit `watch()` sources over `watchEffect()` around mutating helpers, bind composable/async waits and timers to `onScopeDispose`, and key `v-for` on stable IDs rather than translated strings.
- Prioritize OCR quality and robustness.
