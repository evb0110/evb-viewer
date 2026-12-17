#!/usr/bin/env node

import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { dispatchReleaseWorkflow } from './cut-release.mjs';
import { planNightly } from './cut-nightly.mjs';
import { ensureReleaseWorktree, getReleaseWorktreePath, resolvePrimaryCheckout, runCaptured, runInherited } from './release.mjs';

const USAGE = 'Usage: pnpm run release:nightly:publish -- [--if-changed] [--skip-web] [--temp-preview] [--dry-run]';
const NIGHTLY_WEB_URL = 'https://nightly.web.evb-viewer.com/';
const KNOWN_FLAGS = new Set(['--if-changed', '--skip-web', '--temp-preview', '--dry-run']);

/**
 * @param {string[]} argv
 * @returns {{
 *   ifChanged: boolean,
 *   skipWeb: boolean,
 *   tempPreview: boolean,
 *   dryRun: boolean,
 * }}
 */
export function parseNightlyReleaseArgs(argv) {
    const args = argv[0] === '--' ? argv.slice(1) : argv;
    for (const arg of args) {
        if (!KNOWN_FLAGS.has(arg)) {
            throw new Error(USAGE);
        }
    }
    return {
        ifChanged: args.includes('--if-changed'),
        skipWeb: args.includes('--skip-web'),
        tempPreview: args.includes('--temp-preview'),
        dryRun: args.includes('--dry-run'),
    };
}

/**
 * Orchestrates a complete non-prod Nightly publication:
 * 1. Plans the Nightly cut on the current green origin/main commit.
 * 2. Dispatches release.yml (channel=nightly) and captures workflowRunId.
 * 3. Waits for workflowRunId via `ci-wait -r <workflowRunId> -T 7200`.
 * 4. Verifies release status via `node scripts/release/release-status.mjs <tag>`.
 * 5. Unless `--skip-web`, deploys the isolated `evb-viewer-nightly` Vercel
 *    environment (`nightly.web.evb-viewer.com`, or an ephemeral preview with
 *    `--temp-preview`) with `EVB_NOINDEX=1` and `EVB_SENTRY_ENVIRONMENT=nightly`
 *    from the persistent release worktree (never touching `web.evb-viewer.com`,
 *    Yandex, Chrome extension, MS Store, or Landing).
 * @param {string[]} [argv]
 * @param {{
 *   runCommand?: typeof runCaptured,
 *   runStreamed?: typeof runInherited,
 *   planNightlyFn?: typeof planNightly,
 *   dispatchReleaseWorkflowFn?: typeof dispatchReleaseWorkflow,
 *   resolvePrimaryCheckoutFn?: typeof resolvePrimaryCheckout,
 *   ensureReleaseWorktreeFn?: typeof ensureReleaseWorktree,
 *   stdout?: {write: (chunk: string) => unknown},
 *   nodeExecPath?: string,
 *   env?: NodeJS.ProcessEnv,
 * }} [deps]
 */
export async function runNightlyRelease(
    argv = process.argv.slice(2),
    {
        runCommand = runCaptured,
        runStreamed = runInherited,
        planNightlyFn = planNightly,
        dispatchReleaseWorkflowFn = dispatchReleaseWorkflow,
        resolvePrimaryCheckoutFn = resolvePrimaryCheckout,
        ensureReleaseWorktreeFn = ensureReleaseWorktree,
        stdout = process.stdout,
        nodeExecPath = process.execPath,
        env = process.env,
    } = {},
) {
    const options = parseNightlyReleaseArgs(argv);
    const plan = planNightlyFn({ ifChanged: options.ifChanged, runCommand });
    if (plan.skip || !plan.nextVersion || !plan.tag) {
        stdout.write(`Nightly already covers ${plan.candidateSha} (${plan.tag ?? 'latest'}); skipping.\n`);
        return {
            dryRun: options.dryRun,
            skipped: true,
            plan,
        };
    }

    const nextVersion = plan.nextVersion;
    const tag = plan.tag;
    const primaryCheckout = resolvePrimaryCheckoutFn(runCommand);
    const releaseWorktreePath = getReleaseWorktreePath(primaryCheckout);

    if (options.dryRun) {
        const dryRunPayload = {
            ...plan,
            releaseWorktreePath,
            webTarget: options.skipWeb
                ? 'skipped'
                : options.tempPreview
                  ? 'viewer-nightly (preview)'
                  : `viewer-nightly (${NIGHTLY_WEB_URL})`,
        };
        stdout.write(`${JSON.stringify(dryRunPayload, null, 2)}\n`);
        return {
            dryRun: true,
            skipped: false,
            plan: dryRunPayload,
        };
    }

    const repo = runCommand('gh', ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner']);
    if (!repo) {
        throw new Error('Could not determine GitHub repository nameWithOwner via `gh repo view`.');
    }

    const { workflowRunId, runUrl } = await dispatchReleaseWorkflowFn(
        {
            repo,
            candidateSha: plan.candidateSha,
            version: nextVersion,
            channel: 'nightly',
        },
        { runCommand },
    );
    stdout.write(`Dispatched Nightly ${tag} (${plan.candidateSha}): run ${workflowRunId} (${runUrl})\n`);

    runStreamed('ci-wait', ['-r', String(workflowRunId), '-T', '7200']);

    const releaseStatusOutput = runCommand(nodeExecPath, ['scripts/release/release-status.mjs', tag]);
    stdout.write(`${releaseStatusOutput}\n`);

    let webStatus = 'skipped (--skip-web)';
    if (!options.skipWeb) {
        runCommand('git', ['fetch', '--tags', 'origin', 'main']);
        ensureReleaseWorktreeFn(
            {
                primaryCheckout,
                releaseWorktreePath,
                tag,
            },
            { runCommand },
        );
        runCommand('git', ['fetch', '--tags', 'origin', 'main'], { cwd: releaseWorktreePath });
        runCommand('git', ['checkout', '--detach', tag], { cwd: releaseWorktreePath });
        runStreamed('pnpm', ['install', '--frozen-lockfile', '--prefer-offline'], { cwd: releaseWorktreePath });
        const deployArgs = options.tempPreview
            ? ['scripts/deployVercelPrivate.mjs', '--target=viewer-nightly', '--logs']
            : ['scripts/deployVercelPrivate.mjs', '--target=viewer-nightly', '--prod', '--logs'];
        runStreamed(nodeExecPath, deployArgs, {
            cwd: releaseWorktreePath,
            env: {
                ...env,
                EVB_APP_VERSION: nextVersion,
                EVB_NOINDEX: '1',
                EVB_SENTRY_ENVIRONMENT: options.tempPreview ? 'preview' : 'nightly',
            },
        });
        webStatus = options.tempPreview ? 'published temporary Vercel preview (evb-viewer-nightly)' : `published (${NIGHTLY_WEB_URL})`;
    }

    const releaseUrl = `https://github.com/${repo}/releases/tag/${tag}`;
    const summaryLines = [
        '',
        `Nightly release summary: ${tag}`,
        `- commit: ${plan.candidateSha}`,
        `- release URL: ${releaseUrl}`,
        `- workflow run: ${runUrl} (id: ${workflowRunId})`,
        `- release status: verified complete`,
        `- nightly web: ${webStatus}`,
    ];
    stdout.write(`${summaryLines.join('\n')}\n`);

    return {
        dryRun: false,
        skipped: false,
        plan,
        repo,
        workflowRunId,
        runUrl,
        releaseUrl,
        releaseStatusOutput,
        webStatus,
    };
}

const isDirectCliRun = process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectCliRun) {
    try {
        await runNightlyRelease();
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
