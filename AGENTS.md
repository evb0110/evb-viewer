# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- Run `pnpm run lint`, `pnpm run typecheck`, and affected Vitest projects (`pnpm exec vitest run --project unit-*`).
  Before adding `land`, run `node scripts/ci/classify-changed-areas.mjs --local-preland` and execute its affected browser specs and full Electron E2E lanes locally (or on `fleet-host best-linux` when `recommend_linux_host` is true).
  Automated checks enforce architecture boundaries, tokens, icon registration, locale parity, and publication policy.
- Prioritize OCR quality and robustness.
