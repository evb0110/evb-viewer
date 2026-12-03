# Fix evidence

Rules for fixing a defect a user could see or feel: viewer, annotations,
navigation, scroll, zoom, resize, tabs, save, search, OCR, scan cleanup, DjVu.
This protocol covers defect fixes. New behavior needs acceptance evidence in the
running app but no fabricated pre-existing failure.

## The standard

1. Reproduce first. Before changing code, drive the reported scenario in a
   task-owned hidden session of the real app and observe the failure. Follow
   [hidden automation](hidden-electron-automation.md) and
   [session lifecycle](electron-session-lifecycle.md).
2. The action under test uses the actual input path: trusted mouse, wheel,
   keyboard and drag through the session's CDP endpoint, with clicks through
   `clickAsUser`. Backdoors (`callWorkspaceCommand`, `__evbTestApi`,
   `element.click()`, writing `scrollTop`, synthetic `dispatchEvent`, native
   value setters) are permitted for setup only when they preserve the
   preconditions of the report. Paths page input cannot reach are listed in
   [hidden automation](hidden-electron-automation.md#what-automation-cannot-do-as-a-person-does).
3. Assert what the user perceives: rendered text, real layout rectangles, painted
   pixels, saved bytes read back, diagnostics. An internal snapshot may be
   compared with the screen. It never replaces the screen.
4. Red, then green. The same script fails on the pre-fix code for the reported
   symptom, not for startup trouble, and passes after the fix. For a
   timing-dependent failure run both sides several times and report the counts;
   one pair does not establish a race is gone.
5. Record it when the change is visual. Use
   [recorded automation](recorded-automation.md) and review the frames before
   presenting them. Frame review is triage, not the oracle.
6. Keep the reproduction as a regression test in an existing real-app lane when
   the behavior can regress. A regression test in an existing lane needs no
   `Adds-Checks:` trailer. New check infrastructure (a workflow, job, lane,
   hook, CI script, lint rule, vitest project or check script) or flake
   tolerance still needs the owner's request, quoted in an `Adds-Checks:`
   trailer.
7. Name the statement of the
   [behavior contract](../../architecture/behavior-contract.md) the bug violated.
   If none fits, propose one with its applicability condition. List sibling
   scenarios that share the cause and say which ones you checked. When the
   report came from the owner's hands-on use, record it as an issue labelled
   `owner-observed` with its `family:` label, as
   [triage labels](triage-labels.md#origin-and-defect-family) describes.

## Fix chains

When the report belongs to a defect family that was repaired before (see
[triage labels](triage-labels.md#origin-and-defect-family)), or the file you are
about to change has taken three fix commits in the last seven days, do not add
another repair first. In the failing run, trace the user's intent, the owner of
the state involved, the stale completion, and the point where the wrong value was
committed. Then delete the redundant state or lifecycle path, or revert to the
last good state. A fix that grows such a file is rejected on push and in CI by
`scripts/lib/fix-chain.mjs`. It compares the file before and after the commit,
and the fix passes only when neither the line count nor the non-whitespace
character count grows, so cramming code onto fewer, longer lines does not count
as shrinking. Only the owner can waive it, quoted in a `Fix-Chain-Override:`
trailer.

Do not relax a test until it accepts either side of a race. Remove the race in
the product, or leave the test red and report it.

## When reproduction fails

Attempting is mandatory. Succeeding is not. Legitimate reasons: a private
fixture is unavailable, the platform is unreachable, the failure is rare timing,
the path cannot run in a hidden session (packaging, accessibility), or a crash or
data loss needs containment now. After a bounded, documented attempt, continue
with justified diagnosis or containment and report:

- the exact scenario attempted, the environment, and what was observed,
- which conditions of the report could not be recreated,
- the alternative evidence used,
- the residual uncertainty.

Say "unconfirmed" and distinguish a candidate fix from a mitigation. Do not say
"fixed". A failed reproduction is not permission to spend days building a
harness.

## Refactors

A change to these areas that is meant to alter nothing a user perceives is
proved by comparison. Record one hidden real-app script on the base commit, run
the same script on the change, and name every difference as intended or fix it.
The script covers the task's scenario and each path that used code the change
deletes: a shared function, watcher or executor serves several callers, and
removing it for one changes the others. Run the existing real-app test files for
those callers too. A defect the baseline shows on the base commit stays visible
in the comparison and is reported on its own; the refactor does not silently
change it.

## Delegation

Delegation prompts must permit and require the hidden session. Never write
"do not launch Electron" into a worker prompt for a user-facing change. The
author of a reproduction writes its expectations from the report and the
behavior contract before reading the fix; an implementer may challenge a
reproduction but not edit it.

## Tests

- A geometry, lifecycle or interaction fix cannot close on a mock-level test
  alone.
- Do not assert private implementation protocols: internal call sequences, call
  counts, or arguments passed to a mocked collaborator. A boundary interaction
  may be asserted when it is itself the external contract, such as an IPC
  message, a file write, or a native tool invocation.
- When you touch a test, name the external contract it protects, imagine a
  plausible wrong implementation, and check that the test rejects it. If it
  cannot, replace it with one that can, or delete it. If the value is unclear,
  keep it and say so.
- A replacement test must first fail on the original defect.
- A test that did not run reports skipped with a reason. It never reports passed.
- A scenario states the outcome it requires: which checks must have run and which
  things it created must still be there. A skipped check is not a passed check,
  and the positions of the elements that remain say nothing about one that
  vanished.
- A settled-state check says nothing about the transition. When the report is
  about blanking, ignored input or jerky motion, observe during the interaction.

## Red `main`

Wait for the required verdict: `ci-wait -w CI <sha>`. The required workflow's
`gates_ok` job aggregates the selected checks. When a merge has the same tree as an already-passing pull request head and its
base has a successful push run, CI reuses that proof and runs only policy and
`build_wasm` (keeping `browser-wasm` available for web deploys and caches). Otherwise changed-area detection
selects checks against the last successful push. A dispatched run selects every
job. The nightly workflow reports separately; macOS runs smoke nightly and all
lanes on Sunday or dispatch. Heavy, large-PDF and visible-window nightly jobs
keep their own schedules and do not gate publication. A failure your commit introduced is yours: repair it promptly or revert
your commit. Do not widen a tolerance, skip a test, or mark a step allowed to
fail to get green. `node scripts/ci/ci-health.mjs` reports failure trends across
recent runs.

## Intermittent failures

Before rerunning a failed hosted job, read the failing assertion and the value
it received in the job log. A rerun is for a failure whose cause is known to lie
outside the change: the same test fails with the same received value on a branch
that does not contain the change. `main` is not that comparison for a lane it did not run, and a merge whose tree
matches a passing pull request head runs only policy and `build_wasm`. A job that fails before any test starts (checkout, install,
a runner or network outage) has no assertion to read: its log is the evidence,
and it is rerun.

The same received value twice, on one pull request or on two unrelated ones,
points to one defect with one cause, even when the failing tests differ. Look
for the commit that changed what the value reports, for example a log raised to
a warning that a clean-console assertion now sees, and fix it before the next
merge instead of rerunning each job it fails. When nothing changed what the
value reports, treat the failures as separate.

A real-app test that fails on a host shared with other Electron sessions is
rerun once alone, then once on the base commit. A failure the base commit does
not show belongs to the change. When the base commit fails too, one run does not
clear the change: run both several times and compare the counts, as step 4 of
the standard says for a timing-dependent failure.

## Viewer-core integration

Viewer core means `app/modules/pdf-viewer`, `app/modules/document-viewer`,
`app/modules/workspace-shell`, and the annotation session and layers. Several
agents may change viewer core at once, each on a disjoint file set that one
integrating agent assigns (AGENTS.md, Concurrency). Integration is
exclusive from updating the branch through the merge: update it from `origin/main` as
`land-pr` describes, run the affected real-app lane on the result, merge. If `main` moves
in between, update and revalidate.

After local lint, typecheck and each affected Vitest unit project pass in full,
open a non-draft PR without `land`. While `draft_gates`, cubic and CodeRabbit
run, finish the focused local real-app pass.

1. Run the real-app reproduction or verification script required by this standard
   plus any changed or directly relevant E2E test file(s).
2. Run one sanity lane (`e2e-smoke`, or the single directly affected Electron
   lane when the change is scoped to one area).

After `pnpm run build:desktop`,
an Electron lane runs with `bash scripts/test-electron-e2e-headless.sh --no-build <lane>`,
where `node scripts/electron-e2e-lanes.mjs` lists the lanes; a single file in a
lane runs with `bash scripts/test-electron-e2e-headless.sh --no-build <lane> <file>`.
Tests in the `e2e-visible-window` project cannot use the headless script; run them
with `pnpm run test:e2e:visible-window` (or `pnpm exec vitest run --project e2e-visible-window <file>`
after building). Run Electron tests on a host with room and not beside other
Electron sessions on the same host. Before labeling `land`, run affected Linux
browser, native and Rust checks on an idle x86_64 VPS or Kubuntu host when the
PR changes more than 30 files, touches `native/`, or required conflict resolution.
Hosted CI runs the full applicable matrix after labeling.

Run any comparison under [Refactors](#refactors) as part of local verification.
Once local verification passes, proceed when both bots have replied or
10 minutes have elapsed since opening the PR. Batch local and review fixes in
one push and repeat affected checks after corrections. Follow
[landing a PR](../../contributing/local-gates.md#landing-a-pr)
to resolve threads, wait for `draft_gates`, sync with `origin/main`, and label
`land` for auto-merge without a second review wait. If `gates_ok` catches a real
defect, reproduce it and pass the failing test locally before pushing again.
