# EVB Viewer agent rules

Start with [ARCHITECTURE.md](ARCHITECTURE.md) for the engineering map and the [design charter](docs/architecture/design-charter.md) for the binding design rules. Domain terms are in `docs/architecture/glossary.md` (the `CONTEXT.md` that skills mention) and decisions in `docs/architecture/adr/`. Storage details are in [the document store](packages/document-store/README.md), PDF writing in [the page engine](native/pdf-page-ops/README.md), and recognition in [OCR](docs/architecture/ocr.md). Shared personal preferences live in `~/AGENTS.md`.

## Design

- Prefer deletion and reuse. Give each state and lifecycle one owner and derive other views. Validate at trust boundaries with the existing contracts. Extend shared mechanisms instead of adding feature-local copies. New layers replace old ones in the same change.
- Fix chains: once a product file has taken three fix commits in seven days, the next fix there must shrink the file or revert. Delete the redundant state or path; do not add another fence, flag, timer, retry or generation counter. The publication policy enforces this on push and in CI; only the owner can waive it with a `Fix-Chain-Override:` trailer. See [fix evidence](docs/internal/agents/fix-evidence.md#fix-chains).
- Before changing note writing, legacy note-marker recognition or note windows, read [ADR 0003](docs/architecture/adr/0003-notes-are-text-annotations.md).

## Evidence and checks

- A change a user could see or feel follows [fix evidence](docs/internal/agents/fix-evidence.md): reproduce it in a hidden real-app session with real input, show the same script failing before and passing after, and otherwise report "mitigation applied, not confirmed". Expected behavior comes from the [behavior contract](docs/architecture/behavior-contract.md). Never forbid a worker from launching the hidden app for such a change.
- Test what a user perceives: rendered text, real layout, pixels, saved bytes. Do not add tests that assert private call sequences or grep source text.
- New check infrastructure (a workflow, job, lane, hook, CI script, lint rule, vitest project or check script) or flake tolerance needs the owner's request, quoted in an `Adds-Checks:` trailer. A test file in an existing lane needs no trailer. Editing or deleting existing checks needs no trailer.
- After a push, wait for the required verdict with `ci-wait -w CI <sha>`. If your commit broke it, fix or revert promptly; never widen a tolerance or skip a test to get green. When a failure reaches `main` or a release, also fix the gap that let it through, such as an unexercised documented command or a dry run that skipped a real step. Before rerunning a failed hosted job, read in its log why it failed ([intermittent failures](docs/internal/agents/fix-evidence.md#intermittent-failures)).
- Before the first push of a viewer-core change, run locally your real-app verification or changed E2E test file(s) plus one focused real-app sanity pass (`e2e-smoke`, or the single directly affected lane), and fix what they find before opening the pull request ([viewer-core integration](docs/internal/agents/fix-evidence.md#viewer-core-integration)). Let hosted CI run the full parallel Electron E2E and browser-integration matrices instead of duplicating every selected lane locally.
- Every implementation or fix task ends with the `land-pr` skill unless the prompt names another ending: a pull request, one turn of CodeRabbit and cubic review (falling back to local CodeRabbit CLI in parallel with CI when the PR bot is unavailable), and a merge into `main`. A reviewer that is out of quota, rate-limited or down never blocks the merge.
- Concurrency: agents may work in parallel on disjoint file sets. When several change viewer core (`app/modules/pdf-viewer`, `document-viewer`, `workspace-shell`, annotations) at once, one integrating agent assigns the sets; an agent that needs a file outside its set stops and asks that integrator. If updating from `main` brings in changes to files you touched, rerun the affected checks before pushing. Check active threads and branches on every fleet host before starting.
- Work comes from observed behavior: owner-blocking failures, recurring defect families, then failures from ordinary tasks on varied documents. Do not start a static audit program unless the owner asks for one, and do not commit dated audit, ledger or campaign documents; findings become fixes in the thread that found them, or issues when the owner asks for them. A found defect that loses a user's work or damages a saved file is fixed or gets its own issue; a comment on another issue is not its record. The `owner-observed` tracking issue that [triage labels](docs/internal/agents/triage-labels.md) requires still applies. The owner lets agents own issue status here: edit and label issues, and close stale, duplicate or implemented ones with a comment citing the evidence.

## Product rules

- Prioritize OCR quality and robustness. Use the pinned `tesseract-ocr/tessdata_best` models and keep their registry in sync.
- Use tokens from `app/assets/css/main.css`, localize UI strings with `t()` in all nine locale files, and register icons in `clientBundle.icons` in `nuxt.config.ts`.

## Operations

- Before any Electron launch, follow [hidden automation](docs/internal/agents/hidden-electron-automation.md) and [session lifecycle](docs/internal/agents/electron-session-lifecycle.md). For UI evidence and video, use [recorded automation](docs/internal/agents/recorded-automation.md). Sequence dependency installs and Electron launches so `node_modules` is not relinking during a launch.
- Keep worktrees only while their branch is open, keep scratch in `.devkit`, and run Rust builds only when the task touches `native/` (see [workspace hygiene](docs/internal/agents/workspace-hygiene.md)).
- Issues live in GitHub (use `gh`); labels are in [triage labels](docs/internal/agents/triage-labels.md).
- Run Windows checks on the BGK Windows guest (`ssh bgk-win11`), following "Windows checks" in `~/fleet-hosts.md`, or on GitHub Windows runners.
- For an ambiguous Sentry check, start with [Sentry agent check](docs/internal/operations/sentry-agent-check.md), which defines the read-only default.
