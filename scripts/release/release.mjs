#!/usr/bin/env node

import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, lstatSync, mkdirSync, symlinkSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from '../lib/cli-error.mjs';
import {
    assertNoReleaseInFlight,
    assertReleaseCandidate,
    bumpReleaseVersion,
    dispatchReleaseWorkflow,
    planFromNightly,
    releaseVersionParts,
    selectOverlappableCandidate,
} from './cut-release.mjs';
import { assertNightlyAncestry } from './nightly-releases.mjs';
import { resumeCommand, TARGET_IDS } from './publish-web-and-extension.mjs';
import { isReleaseTagForChannel } from './releaseTag.mjs';

/** @typedef {import('./publish-web-and-extension.mjs').TPublishTargetId} TPublishTargetId */

/** @type {Set<'patch'|'minor'|'major'>} */
const LEVELS = new Set(['patch', 'minor', 'major']);
const USAGE =
    'Usage: pnpm release -- [patch|minor|major] [--level patch|minor|major] [--skip-web] [--from-nightly] [--native] [--dry-run]\n       pnpm release -- --resume-web vX.Y.Z [--skip-vercel] [--skip-yandex] [--skip-extension] [--dry-run]';
const RELEASE_WORKTREE_KEEP_CONTENT = [
    'owner: pnpm release',
    'reason: persistent release worktree with warm caches and secret symlinks (.env.yandex.local, .vercel)',
    'cleanup: remove when phase 2 moves web/extension publishing into release.yml',
    '',
].join('\n');
const SYMLINKED_SECRET_ENTRIES = ['.env.yandex.local', '.vercel'];

/** @typedef {(command: string, args: string[], options?: import('node:child_process').ExecFileSyncOptions) => string} TCommandRunner */

/**
 * @param {string} command
 * @param {string[]} args
 * @param {import('node:child_process').ExecFileSyncOptions} [options]
 * @returns {string}
 */
export function runCaptured(command, args, options = {}) {
    return String(
        execFileSync(command, args, {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'pipe'],
            ...options,
        }),
    ).trim();
}

/**
 * @param {string} command
 * @param {string[]} args
 * @param {import('node:child_process').ExecFileSyncOptions} [options]
 */
export function runInherited(command, args, options = {}) {
    execFileSync(command, args, {
        stdio: 'inherit',
        ...options,
    });
}

/** @param {string[]} args What follows `--resume-web`. */
function parseResumeArgs([tag = '', ...flags]) {
    const skippedTargets = TARGET_IDS.filter((id) => flags.includes(`--skip-${id}`));
    const known = new Set(['--dry-run', ...TARGET_IDS.map((id) => `--skip-${id}`)]);
    if (!isReleaseTagForChannel(tag, 'stable') || flags.some((flag) => !known.has(flag)) || skippedTargets.length === TARGET_IDS.length) {
        throw new Error(USAGE);
    }
    return { dryRun: flags.includes('--dry-run'), resume: { tag, skippedTargets } };
}

/**
 * @param {string[]} argv
 * @returns {{
 *   level: 'patch' | 'minor' | 'major',
 *   skipWeb: boolean,
 *   fromNightly: boolean,
 *   dryRun: boolean,
 *   native?: true,
 *   resume?: {tag: string, skippedTargets: TPublishTargetId[]},
 * }}
 */
export function parseReleaseArgs(argv) {
    const args = argv[0] === '--' ? argv.slice(1) : argv;
    if (args[0] === '--resume-web') {
        return { level: 'patch', skipWeb: false, fromNightly: false, ...parseResumeArgs(args.slice(1)) };
    }
    /** @type {'patch' | 'minor' | 'major' | null} */
    let level = null;
    let skipWeb = false;
    let fromNightly = false;
    let dryRun = false;
    let native = false;

    for (let index = 0; index < args.length; index += 1) {
        const arg = args[index];
        if (!arg) {
            continue;
        }
        if (arg === '--skip-web') {
            skipWeb = true;
            continue;
        }
        if (arg === '--from-nightly') {
            fromNightly = true;
            continue;
        }
        if (arg === '--native') {
            native = true;
            continue;
        }
        if (arg === '--dry-run') {
            dryRun = true;
            continue;
        }
        if (arg === '--level') {
            const next = args[index + 1];
            if (!next || !LEVELS.has(/** @type {'patch'|'minor'|'major'} */ (next))) {
                throw new Error(USAGE);
            }
            if (level !== null && level !== next) {
                throw new Error(USAGE);
            }
            level = /** @type {'patch'|'minor'|'major'} */ (next);
            index += 1;
            continue;
        }
        if (arg.startsWith('--level=')) {
            const value = arg.slice('--level='.length);
            if (!LEVELS.has(/** @type {'patch'|'minor'|'major'} */ (value))) {
                throw new Error(USAGE);
            }
            if (level !== null && level !== value) {
                throw new Error(USAGE);
            }
            level = /** @type {'patch'|'minor'|'major'} */ (value);
            continue;
        }
        if (arg.startsWith('--')) {
            throw new Error(USAGE);
        }
        if (!LEVELS.has(/** @type {'patch'|'minor'|'major'} */ (arg))) {
            throw new Error(USAGE);
        }
        if (level !== null && level !== arg) {
            throw new Error(USAGE);
        }
        level = /** @type {'patch'|'minor'|'major'} */ (arg);
    }

    const resolvedLevel = level ?? 'patch';
    if (fromNightly && resolvedLevel !== 'patch') {
        throw new Error(USAGE);
    }

    return {
        level: resolvedLevel,
        skipWeb,
        fromNightly,
        dryRun,
        ...(native ? { native } : {}),
    };
}

/**
 * Resolves the primary git checkout path from `git worktree list --porcelain`
 * (always the first `worktree ` entry).
 * @param {TCommandRunner} [runCommand]
 * @returns {string}
 */
export function resolvePrimaryCheckout(runCommand = runCaptured) {
    const porcelain = runCommand('git', ['worktree', 'list', '--porcelain']);
    for (const line of porcelain.split('\n')) {
        if (line.startsWith('worktree ')) {
            const candidate = line.slice('worktree '.length).trim();
            if (candidate) {
                return candidate;
            }
        }
    }
    throw new Error('Could not resolve primary git checkout from `git worktree list --porcelain`.');
}

/**
 * @param {string} primaryCheckout
 * @returns {string}
 */
export function getReleaseWorktreePath(primaryCheckout) {
    return path.join(primaryCheckout, '.devkit', 'release-worktree');
}

/**
 * @param {string} filePath
 * @returns {boolean}
 */
function pathOrSymlinkExists(filePath) {
    try {
        lstatSync(filePath);
        return true;
    } catch {
        return false;
    }
}

/**
 * Ensures the persistent release worktree exists at
 * `<primaryCheckout>/.devkit/release-worktree` with a `.keep` marker and
 * symlinks to `.env.yandex.local` and `.vercel` when present in the primary
 * checkout.
 * @param {{
 *   primaryCheckout: string,
 *   releaseWorktreePath: string,
 *   tag: string,
 * }} params
 * @param {{
 *   runCommand?: TCommandRunner,
 *   existsFn?: typeof existsSync,
 *   pathOrSymlinkExistsFn?: typeof pathOrSymlinkExists,
 *   mkdirFn?: typeof mkdirSync,
 *   writeFileFn?: typeof writeFileSync,
 *   symlinkFn?: typeof symlinkSync,
 * }} [deps]
 */
export function ensureReleaseWorktree(
    { primaryCheckout, releaseWorktreePath, tag },
    {
        runCommand = runCaptured,
        existsFn = existsSync,
        pathOrSymlinkExistsFn = pathOrSymlinkExists,
        mkdirFn = mkdirSync,
        writeFileFn = writeFileSync,
        symlinkFn = symlinkSync,
    } = {},
) {
    mkdirFn(path.dirname(releaseWorktreePath), { recursive: true });
    if (!existsFn(releaseWorktreePath)) {
        runCommand('git', ['worktree', 'add', '--detach', releaseWorktreePath, tag]);
    }
    const keepPath = path.join(releaseWorktreePath, '.keep');
    if (!existsFn(keepPath)) {
        writeFileFn(keepPath, RELEASE_WORKTREE_KEEP_CONTENT, 'utf8');
    }
    for (const entry of SYMLINKED_SECRET_ENTRIES) {
        const sourcePath = path.join(primaryCheckout, entry);
        const targetPath = path.join(releaseWorktreePath, entry);
        if (existsFn(sourcePath) && !pathOrSymlinkExistsFn(targetPath)) {
            symlinkFn(sourcePath, targetPath);
        }
    }
}

/**
 * Copies the built Chrome extension zip from the release worktree into the
 * primary checkout's `dist-chrome-extension/` directory if they differ.
 * @param {{
 *   primaryCheckout: string,
 *   releaseWorktreePath: string,
 *   version: string,
 * }} params
 * @param {{
 *   existsFn?: typeof existsSync,
 *   mkdirFn?: typeof mkdirSync,
 *   copyFileFn?: typeof copyFileSync,
 * }} [deps]
 * @returns {string | null}
 */
export function copyExtensionZipToPrimary(
    { primaryCheckout, releaseWorktreePath, version },
    { existsFn = existsSync, mkdirFn = mkdirSync, copyFileFn = copyFileSync } = {},
) {
    const zipName = `evb-viewer-chrome-${version}.zip`;
    const sourceZip = path.join(releaseWorktreePath, 'dist-chrome-extension', zipName);
    if (!existsFn(sourceZip)) {
        return null;
    }
    if (path.resolve(primaryCheckout) === path.resolve(releaseWorktreePath)) {
        return sourceZip;
    }
    const destinationDir = path.join(primaryCheckout, 'dist-chrome-extension');
    const destinationZip = path.join(destinationDir, zipName);
    mkdirFn(destinationDir, { recursive: true });
    copyFileFn(sourceZip, destinationZip);
    return destinationZip;
}

/**
 * The steps after the desktop release: check that it is complete, then publish
 * the web apps and the Chrome extension from the release worktree. Every
 * failure says how to continue with this tag, because another
 * `pnpm release -- minor` would make a new release.
 * @param {{
 *   primaryCheckout: string,
 *   releaseWorktreePath: string,
 *   tag: string,
 *   skippedTargets: TPublishTargetId[],
 *   skipWeb: boolean,
 * }} params
 * @param {{
 *   runCommand: TCommandRunner,
 *   runStreamed: typeof runInherited,
 *   ensureReleaseWorktreeFn: typeof ensureReleaseWorktree,
 *   copyExtensionZipToPrimaryFn: typeof copyExtensionZipToPrimary,
 *   stdout: {write: (chunk: string) => unknown},
 *   nodeExecPath: string,
 * }} deps
 */
function finishRelease(
    { primaryCheckout, releaseWorktreePath, tag, skippedTargets, skipWeb },
    { runCommand, runStreamed, ensureReleaseWorktreeFn, copyExtensionZipToPrimaryFn, stdout, nodeExecPath },
) {
    let next = skipWeb
        ? `check it again with: node scripts/release/release-status.mjs ${tag}`
        : `continue with: ${resumeCommand(
              TARGET_IDS.filter((id) => !skippedTargets.includes(id)),
              tag,
          )}`;
    try {
        const releaseStatusOutput = runCommand(nodeExecPath, ['scripts/release/release-status.mjs', tag]);
        stdout.write(`${releaseStatusOutput}\n`);
        if (skipWeb) {
            return { releaseStatusOutput, webStatus: 'skipped (--skip-web)', copiedExtensionZip: null };
        }
        runCommand('git', ['fetch', '--tags', 'origin', 'main']);
        ensureReleaseWorktreeFn({ primaryCheckout, releaseWorktreePath, tag }, { runCommand });
        runCommand('git', ['fetch', '--tags', 'origin', 'main'], { cwd: releaseWorktreePath });
        runCommand('git', ['checkout', '--detach', tag], { cwd: releaseWorktreePath });
        runStreamed('pnpm', ['install', '--frozen-lockfile', '--prefer-offline'], { cwd: releaseWorktreePath });
        const resume = next;
        next = `continue with the resume command above, or for all of it ${resume}`;
        runStreamed(nodeExecPath, ['scripts/release/publish-web-and-extension.mjs', ...skippedTargets.map((id) => `--skip-${id}`)], {
            cwd: releaseWorktreePath,
            env: { ...process.env, EVB_RELEASE_TAG: tag },
        });
        next = `the web apps and the extension are published; copy the extension zip from ${releaseWorktreePath}/dist-chrome-extension`;
        const copiedExtensionZip = skippedTargets.includes('extension')
            ? null
            : copyExtensionZipToPrimaryFn({ primaryCheckout, releaseWorktreePath, version: tag.slice(1) });
        return {
            releaseStatusOutput,
            webStatus: copiedExtensionZip ? `published (extension zip copied to ${copiedExtensionZip})` : 'published',
            copiedExtensionZip,
        };
    } catch (error) {
        throw new Error(`${getCliErrorMessage(error)}\n${tag} can be public already, so do not start another release: ${next}`, {
            cause: error,
        });
    }
}

/**
 * Publishes the web apps and the extension of a release that is already public.
 * @param {{tag: string, skippedTargets: TPublishTargetId[]}} resume
 * @param {boolean} dryRun
 * @param {Parameters<typeof finishRelease>[1] & {resolvePrimaryCheckoutFn: typeof resolvePrimaryCheckout}} deps
 */
function resumeWeb({ tag, skippedTargets }, dryRun, { resolvePrimaryCheckoutFn, ...deps }) {
    const { runCommand, stdout } = deps;
    runCommand('git', ['fetch', '--tags', 'origin', 'main']);
    const commit = runCommand('git', ['rev-parse', '--verify', `refs/tags/${tag}^{commit}`]);
    const primaryCheckout = resolvePrimaryCheckoutFn(runCommand);
    const releaseWorktreePath = getReleaseWorktreePath(primaryCheckout);
    const plan = { tag, commit, targets: TARGET_IDS.filter((id) => !skippedTargets.includes(id)), releaseWorktreePath };
    if (dryRun) {
        stdout.write(`${JSON.stringify(plan, null, 2)}\n`);
        return { dryRun, plan };
    }
    const finished = finishRelease({ primaryCheckout, releaseWorktreePath, tag, skippedTargets, skipWeb: false }, deps);
    stdout.write(`\nRelease ${tag}: ${plan.targets.join(', ')} ${finished.webStatus}\n`);
    return { dryRun, plan, ...finished };
}

/**
 * Orchestrates a full overlapping release:
 * 1. Checks no release is in flight and fetches tags + main.
 * 2. Selects an overlappable candidate (green or in_progress ci.yml push run).
 * 3. Dispatches release.yml on main and captures workflowRunId.
 * 4. Waits for workflowRunId via `ci-wait -r <workflowRunId> -T 7200`.
 * 5. Verifies release status via `node scripts/release/release-status.mjs vX.Y.Z`.
 * 6. Unless `--skip-web`, publishes web + Chrome extension from the persistent
 *    release worktree and copies the extension zip to the primary checkout.
 * 7. Prints a summary report.
 * @param {string[]} [argv]
 * @param {{
 *   runCommand?: TCommandRunner,
 *   runStreamed?: typeof runInherited,
 *   assertNoReleaseInFlightFn?: typeof assertNoReleaseInFlight,
 *   selectOverlappableCandidateFn?: typeof selectOverlappableCandidate,
 *   planFromNightlyFn?: typeof planFromNightly,
 *   assertNightlyAncestryFn?: typeof assertNightlyAncestry,
 *   assertReleaseCandidateFn?: typeof assertReleaseCandidate,
 *   dispatchReleaseWorkflowFn?: typeof dispatchReleaseWorkflow,
 *   resolvePrimaryCheckoutFn?: typeof resolvePrimaryCheckout,
 *   ensureReleaseWorktreeFn?: typeof ensureReleaseWorktree,
 *   copyExtensionZipToPrimaryFn?: typeof copyExtensionZipToPrimary,
 *   stdout?: {write: (chunk: string) => unknown},
 *   nodeExecPath?: string,
 * }} [deps]
 */
export async function runRelease(
    argv = process.argv.slice(2),
    {
        runCommand = runCaptured,
        runStreamed = runInherited,
        assertNoReleaseInFlightFn = assertNoReleaseInFlight,
        selectOverlappableCandidateFn = selectOverlappableCandidate,
        planFromNightlyFn = planFromNightly,
        assertNightlyAncestryFn = assertNightlyAncestry,
        assertReleaseCandidateFn = assertReleaseCandidate,
        dispatchReleaseWorkflowFn = dispatchReleaseWorkflow,
        resolvePrimaryCheckoutFn = resolvePrimaryCheckout,
        ensureReleaseWorktreeFn = ensureReleaseWorktree,
        copyExtensionZipToPrimaryFn = copyExtensionZipToPrimary,
        stdout = process.stdout,
        nodeExecPath = process.execPath,
    } = {},
) {
    const options = parseReleaseArgs(argv);
    if (options.resume) {
        return resumeWeb(options.resume, options.dryRun, {
            runCommand,
            runStreamed,
            resolvePrimaryCheckoutFn,
            ensureReleaseWorktreeFn,
            copyExtensionZipToPrimaryFn,
            stdout,
            nodeExecPath,
        });
    }

    // Step 1: Preflight in-flight check and fetch tags + main.
    assertNoReleaseInFlightFn({ runCommand });
    runCommand('git', ['fetch', '--tags', 'origin', 'main']);

    // Step 2: Select candidate and compute next version/tag.
    const primaryCheckout = resolvePrimaryCheckoutFn(runCommand);
    const releaseWorktreePath = getReleaseWorktreePath(primaryCheckout);

    /** @type {{
     *   candidateSha: string,
     *   candidateCiRunId: number,
     *   candidateCiRunUrl: string,
     *   candidateCiStatus: 'success' | 'in_progress',
     *   currentVersion: string,
     *   nextVersion: string,
     *   tag: string,
     *   releaseWorktreePath: string,
     * }} */
    let plan;
    if (options.fromNightly) {
        const nightlyPlan = planFromNightlyFn(runCommand);
        plan = {
            candidateSha: nightlyPlan.candidateSha,
            candidateCiRunId: nightlyPlan.candidateCiRunId,
            candidateCiRunUrl: nightlyPlan.candidateCiRunUrl,
            candidateCiStatus: 'success',
            currentVersion: nightlyPlan.currentVersion,
            nextVersion: nightlyPlan.nextVersion,
            tag: nightlyPlan.tag,
            releaseWorktreePath,
        };
    } else {
        const selected = selectOverlappableCandidateFn({ runCommand });
        if (!selected.lastTag) {
            throw new Error('No stable release tag exists to derive the next version from.');
        }
        const current = releaseVersionParts(selected.lastTag);
        const nextVersion = bumpReleaseVersion(current, options.level);
        assertNightlyAncestryFn(nextVersion, selected.sha, runCommand);
        assertReleaseCandidateFn({ candidateSha: selected.sha, version: nextVersion }, { runCommand });
        plan = {
            candidateSha: selected.sha,
            candidateCiRunId: selected.run.id,
            candidateCiRunUrl: selected.run.html_url ?? '',
            candidateCiStatus: selected.ciStatus,
            currentVersion: current.join('.'),
            nextVersion,
            tag: `v${nextVersion}`,
            releaseWorktreePath,
        };
    }

    if (options.dryRun) {
        const dryRunPayload = {
            candidateSha: plan.candidateSha,
            candidateCiRunId: plan.candidateCiRunId,
            candidateCiStatus: plan.candidateCiStatus,
            currentVersion: plan.currentVersion,
            nextVersion: plan.nextVersion,
            tag: plan.tag,
            releaseWorktreePath: plan.releaseWorktreePath,
        };
        stdout.write(`${JSON.stringify(dryRunPayload, null, 2)}\n`);
        return {
            dryRun: true,
            plan: dryRunPayload,
        };
    }

    // Step 3: Dispatch release.yml on main and capture workflowRunId.
    const repo = runCommand('gh', ['repo', 'view', '--json', 'nameWithOwner', '--jq', '.nameWithOwner']);
    if (!repo) {
        throw new Error('Could not determine GitHub repository nameWithOwner via `gh repo view`.');
    }
    const { workflowRunId, runUrl } = await dispatchReleaseWorkflowFn(
        {
            repo,
            candidateSha: plan.candidateSha,
            version: plan.nextVersion,
            channel: 'stable',
            ...(options.native ? { desktop: /** @type {const} */ ('native') } : {}),
        },
        { runCommand },
    );
    stdout.write(`Dispatched release.yml for ${plan.tag} (${plan.candidateSha}): run ${workflowRunId} (${runUrl})\n`);

    // Step 4: Wait for the exact workflow run ID (never by candidate SHA).
    runStreamed('ci-wait', ['-r', String(workflowRunId), '-T', '7200']);

    // Steps 5 and 6: The desktop release can be public from here on.
    const { releaseStatusOutput, webStatus, copiedExtensionZip } = finishRelease(
        { primaryCheckout, releaseWorktreePath, tag: plan.tag, skippedTargets: [], skipWeb: options.skipWeb },
        { runCommand, runStreamed, ensureReleaseWorktreeFn, copyExtensionZipToPrimaryFn, stdout, nodeExecPath },
    );

    // Step 7: Print clean summary report.
    const releaseUrl = `https://github.com/${repo}/releases/tag/${plan.tag}`;
    const summaryLines = [
        '',
        `Release summary: ${plan.tag}`,
        `- commit: ${plan.candidateSha}`,
        `- release URL: ${releaseUrl}`,
        `- workflow run: ${runUrl} (id: ${workflowRunId})`,
        `- release status: verified complete`,
        `- web & extension: ${webStatus}`,
    ];
    stdout.write(`${summaryLines.join('\n')}\n`);

    return {
        dryRun: false,
        plan,
        repo,
        workflowRunId,
        runUrl,
        releaseUrl,
        releaseStatusOutput,
        webStatus,
        copiedExtensionZip,
    };
}

const isDirectCliRun = process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectCliRun) {
    try {
        await runRelease();
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
