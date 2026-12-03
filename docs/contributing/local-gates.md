# Local checks

Use focused checks while editing and run the full affected checks before
pushing. CI selects platform and Electron lanes from the changed areas.

The pre-push hook runs the publication policy first, then `pnpm typecheck` only
when a pushed range includes TypeScript or Vue files. It reads the ref-update
lines once, so first pushes, force pushes, deletions, and multiple ref updates
use the push's actual ranges. It does not run unit tests.
For a rare deliberate bypass, set `EVB_SKIP_PRE_PUSH_VERIFICATION=1` for that
push. The attribution check still runs.

| Change             | Useful checks                                                              |
| ------------------ | -------------------------------------------------------------------------- |
| Documentation      | Checks for the changed document or executable example                      |
| Ordinary test edit | The changed suite and relevant typing                                      |
| App behavior       | Affected lint, types, and behavior tests                                   |
| Native behavior    | Relevant Rust tests and lint, plus the affected boundary or platform proof |
| Build or packaging | Build and packaged-artifact checks that exercise the changed contract      |

The native PDF integration and oracle tests resolve external `pdftotext`,
`pdftoppm`, `pdfimages`, and `pdfinfo` strictly from `EVB_*_PATH` environment
variables or `PATH` (CI installs `poppler-utils` on Linux and Homebrew Poppler
on macOS nightly); product code never invokes Poppler and uses the shipped
WebAssembly engines (`public/wasm/`, `resources/wasm/`) and the isolated PDF.js
raster host. On Windows, run `pnpm.cmd fetch:runtime-binaries` once before
`cargo test --manifest-path native/Cargo.toml --workspace`.

Unknown impact uses the planner's broader fallback. Shared test helpers,
fixtures, runners, compiler settings, and dependencies can affect consumers
beyond the edited file. A regression test should fail on the defect it claims
to detect. Keep observable assertions; avoid freezing source spelling or a
particular file layout.

## Checks before pushing

Run `pnpm run lint`, `pnpm run typecheck`, and the entire affected Vitest unit
projects. Use `pnpm run test:unit` for the full suite or `pnpm exec vitest run`
with each affected `--project unit-*` named explicitly. A focused test file is
for iteration. Use `pnpm run format:check` to check formatting.

For changes to `native/`, `electron/`, or `packages/document-store/`, including
native or Electron changes brought in by a merge from `origin/main`, prepare
the WASM artifacts and rebuild Electron, then run native integration before
pushing.

```sh
node scripts/ensure-wasm-artifacts.mjs && pnpm run build:electron
pnpm exec vitest run --project native-integration
```

A `unit-*` test taking more than 1,500 ms on Apple Silicon can hit Vitest's 5 s
timeout on 4-vCPU Ubuntu CI. Move fixture, PDF, and file setup into `beforeAll`
and rerun the project before pushing.

## Landing a PR

1. After local lint, typecheck, and affected unit projects pass, open a
   non-draft PR without `land`. Cubic, CodeRabbit, and the roughly five-minute
   `draft_gates` run can start while you finish
   [local real-app verification](../internal/agents/fix-evidence.md#viewer-core-integration),
   including changed E2E files and `e2e-smoke` or the directly affected lane.
2. Once local verification passes, proceed when both bots have replied or
   10 minutes have elapsed since opening the PR. Use local CodeRabbit CLI as
   the fallback only if neither bot has replied. Batch all local and review
   fixes in one push after rechecking the affected projects. Reply to and
   resolve all review threads, then wait for `draft_gates` on the current head.
3. Sync with `origin/main` if behind, revalidate affected checks, and wait for
   fast gates on any updated head. Before adding `land`, run the affected
   Linux browser, native, and Rust checks on an idle x86_64 VPS or Kubuntu host
   for PRs changing more than 30 files, touching `native/`, or requiring
   conflict resolution.
4. Run `gh pr edit --add-label land && gh pr merge --auto --merge` to start the
   full applicable matrix and merge on `gates_ok`. A second review round does
   not gate labeling. If the matrix finds a real defect, reproduce it and pass
   the failing test locally before pushing a correction.

## Adding a check

New check infrastructure is a deliberate decision, not a by-product of a task.
A commit that adds a workflow, job, action, git hook, CI script, vitest
project, `package.json` check script, custom lint rule, or gate policy entry
must carry an `Adds-Checks:` trailer that quotes the owner's request for it:

```
Add Windows filesystem acceptance job

Adds-Checks: owner asked for "a real Windows filesystem job in CI"
```

`scripts/check-publication-policy.mjs` enforces this in the commit-msg hook,
the pre-push hook, and the CI publication-policy job. A test file in an
existing lane needs no trailer, and deleting or editing an existing check needs
no trailer. Audit past additions with `git log --grep=Adds-Checks`.

The same trailer covers flake tolerance. A test retry, a wall-clock sleep in a
test, a raised `testTimeout` or `hookTimeout`, a per-test timeout argument, an
`[INFRA]` retry marker, a `continue-on-error` step, a retried packaging step,
or a changed `timeout-minutes` needs the user's words too. See
[Flaky checks](#flaky-checks).

## Routine CI

Push CI has one required verdict, `ci.yml`'s `gates_ok`, described in
[the CI guide](./ci.md): lint, upstream browser WASM build, typecheck and unit
tests, the Rust, strict build, native PDF integration, Windows atomic
replacement, browser integration, scan-cleanup oracle and landing jobs its
changed areas select, and the selected Electron E2E lanes as a Linux matrix, in
about fifteen minutes. The release cutter reads only this verdict.
[ci-nightly.yml](../../.github/workflows/ci-nightly.yml) reports the slow,
large-fixture, second-platform and timing-budget checks and never gates.

Routine CI runs the unit suite without coverage instrumentation. Coverage is an
optional diagnostic without percentage thresholds.

Every push to main runs `ci.yml` to completion; a newer push does not cancel
it. The changed-area classifier diffs from the last push whose run succeeded,
so lanes that an unfinished or failed run has not verified are selected again
by the next run. A merge whose tree is already proven runs only Build Browser
WASM, policy and classification. See the four conditions in
[the CI guide](./ci.md#changed-areas). Build Browser WASM
produces `browser-wasm` once for `unit`, `strict_build` and
`browser_integration`. Strict Build produces the one Linux desktop and native
bundle consumed by the Electron E2E lanes, native PDF integration and
scan-cleanup oracles. Nightly macOS runs smoke Monday to Saturday and all eight
ordinary lanes on Sunday and manual dispatch.

### A red verdict

A red `gates_ok` has one owner: the commit that turned it red. Before
diagnosing anything, run:

```
node scripts/ci/ci-health.mjs --sha <sha>
```

It prints each job as `NEW` or `INHERITED` and names the
first bad SHA per failing job. When superseded runs hide where a job broke, it
lists the pushes the break could be in instead of one SHA. An `INHERITED` failure is another commit's
defect; do not re-diagnose it and do not treat it as a reason to stop pushing.
A `NEW` failure is fixed in the next commit or reverted. Neither case justifies
widening a tolerance, adding a retry, or marking a step `continue-on-error`.

## Flaky checks

A check that fails without a related change is either broken or measuring
something nondeterministic. Both are defects in the check. Fix the cause or
delete the check. Do not add a retry, a sleep, a longer timeout, or
`continue-on-error` to make it pass; each of those hides the defect, slows
every run, and needs an `Adds-Checks:` trailer with the user's words.

- Diagnose from the run: `node scripts/ci/ci-health.mjs --days 7` lists
  failure and cancellation rates, commits whose reruns flipped between red and
  green, the jobs and steps that fail most, the slowest green jobs, and the
  first red commit, subject, run, and matching failure lines for each failing
  job. `--sha <sha>` answers the narrower question of whether this commit broke
  anything or inherited it.
- A failure that starts at one commit and repeats on every later run is a
  regression in that commit, not flake. Fix the product or the test.
- A `vi.mock` factory for a module under `app/` or `electron/` spreads
  `await importOriginal()` and overrides only what the test controls. A
  hand-written partial mock throws `No "<name>" export is defined on the mock`
  for every test of that module the moment the module gains an export, which
  breaks other writers' tests without touching them. Modules whose load starts
  workers, writes files, logs, or touches Electron main-process APIs stay
  wholesale mocks.
- Deep-equality on large buffers, real sleeps, and shared fixtures under
  parallel writers are the usual causes of slow and unstable tests. Compare
  bytes with `Buffer#equals`, wait on events or `expect.poll`, and give each
  test its own temporary directory.

A failing behavior test needs diagnosis. A broken test or measurement needs
repair. Passing local tests do not establish behavior on an untested platform.
There are no source-line, test-file-length, assertion-count, or coverage quotas.
Type checking checks types; tests check behavior. Neither needs a second system
counting how its source was written.

## Reuse and parallel work

OxLint runs without a lint cache. Stylelint, TypeScript, and Vitest use their own
caches. Avoid overlapping
dependency installation or shared-output rebuilds with tests that consume those
files.

## Explicit broad and release checks

Use `node scripts/run-all-gates.mjs` when complete local release verification
is required. It runs the direct lint, typecheck, unit, strict-build, bundle
integrity, Electron smoke, and release-verification commands in sequence.

Select stress, fuzz, exhaustive corpora, and platform commands for the risks they
exercise. Do not append every available suite to each release or repeat checks
already completed on the same artifact. Release commands and hosted evidence
requirements are documented in [releasing.md](./releasing.md).

Before any local Electron launch, follow
[hidden-electron-automation.md](../internal/agents/hidden-electron-automation.md). A hidden
macOS launch requires the verified copied app bundle and the shared launcher.

## Compiler and build boundaries

`pnpm typecheck` uses vue-tsc for the Nuxt app and Vue files, and the TypeScript 7
native compiler for the workspace projects. A diagnostic can occur in only one
of these checks. Identify the owning compiler before changing a type or option.

Strict desktop builds require the pinned Rust toolchain and the
`wasm32-unknown-unknown` and `wasm32-wasip1-threads` targets. They verify generated WASM fingerprints. A web-only
session can use the committed fallback artifacts; a release must use artifacts
that match its sources. Local packaging reuses a strict build only when a build
receipt (`EVB_RELEASE_BUILD_RECEIPT`) proves that its sources, toolchain, compiled
configuration and outputs are unchanged; without a receipt it rebuilds.
