#!/usr/bin/env node
import { pathToFileURL } from 'node:url';
import { run } from './command-runner.mjs';
import { isTransientGitHubCliError, listWorkflowRuns } from './github-workflow-run.mjs';

export const ACTIVE_RELEASE_RUN_STATUSES = new Set(['queued', 'in_progress', 'waiting', 'requested', 'pending']);

/**
 * Checks whether any live (non-drill) `release.yml` run (Stable `Release v*`,
 * Electron `Nightly v*`, or `Next v*`) is currently active. Kept strictly
 * inside `scripts/` with no external imports so `publication_policy`'s
 * `scripts`-only sparse checkout can enforce the `.github/` freeze on PRs
 * (GitHub rejects workflow-token `POST git/refs` and `POST /releases` with 403
 * when `.github/` diverges from the candidate commit). Ignores dry-run/drill
 * runs (`* drill *`) and completed runs.
 * @param {{
 *   runCommand?: typeof run | undefined,
 *   listWorkflowRunsFn?: typeof listWorkflowRuns | undefined,
 * }} [options]
 */
export function assertNoLiveReleaseInFlight({ runCommand = run, listWorkflowRunsFn = listWorkflowRuns } = {}) {
    let runs;
    try {
        runs = listWorkflowRunsFn('release.yml', { runCommand, limit: 100 });
    } catch (error) {
        if (!isTransientGitHubCliError(error)) {
            throw error;
        }
        runs = listWorkflowRunsFn('release.yml', { runCommand, limit: 100 });
    }
    const activeLiveRun = runs.find((runInfo) => {
        if (!ACTIVE_RELEASE_RUN_STATUSES.has(String(runInfo.status ?? ''))) {
            return false;
        }
        const title = String(runInfo.displayTitle ?? '');
        if (/\bdrill\b/iu.test(title)) {
            return false;
        }
        // Live releases run either on main (`workflow_dispatch` for Next/Nightly/Stable)
        // or on a Stable release tag (`push` on `v*`).
        return (
            (runInfo.event === 'workflow_dispatch' && runInfo.headBranch === 'main') ||
            (runInfo.event === 'push' && /^v\d+\.\d+\.\d+$/u.test(String(runInfo.headBranch ?? ''))) ||
            /^(?:Next|Nightly|Release)\s+v/u.test(title)
        );
    });
    if (activeLiveRun) {
        const label = activeLiveRun.displayTitle || `run ${activeLiveRun.databaseId ?? 'unknown'}`;
        throw new Error(
            `Active live release in flight (${label}, status: ${activeLiveRun.status}, ${activeLiveRun.url}). ` +
                '.github/ changes stay frozen while release.yml is active (until the Next draft is ready or Electron/Stable publishes) because GitHub rejects workflow-token POST git/refs and POST /releases with 403 when .github/ diverges from the release commit. ' +
                'Re-run Publication Policy after the release run finishes.',
        );
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    assertNoLiveReleaseInFlight();
}
