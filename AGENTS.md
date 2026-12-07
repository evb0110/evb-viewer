# EVB Viewer agent rules

- Shared fleet rules live in `~/AGENTS.md`.
- Give each state and lifecycle one owner. Validate only at trust boundaries.
  Prefer deleting redundant paths over adding wrappers or guards.
- Verify user-visible changes in a hidden real-app session with real input.
  Test observable behavior over private call sequences.
- Run `pnpm run lint`, `pnpm run typecheck`, and affected Vitest projects (`pnpm exec vitest run --project unit-*`) before pushing.
  Check `node scripts/ci/classify-changed-areas.mjs --local-preland` for affected unit projects, scan-cleanup oracles, and Mac/Windows host gates; let the hosted `land` matrix gate Linux browser and Electron E2E lanes, and use `fleet-preland` to reproduce any hosted failure before pushing a fix.
  Automated checks enforce architecture boundaries, tokens, icon registration, locale parity, and publication policy.
- Prioritize OCR quality and robustness.
