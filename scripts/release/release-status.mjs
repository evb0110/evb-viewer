#!/usr/bin/env node

import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { listWorkflowRuns } from './github-workflow-run.mjs';
import { run } from './shared.mjs';
import { androidAssetNames } from './androidReleaseArtifacts.mjs';
import { isReleaseTagForChannel } from './releaseTag.mjs';
import { verifyMirrorObjects } from './verifyReleaseMirror.mjs';

// The release workflow reads these public pins from repository variables; a local
// status check fetches the same values so its mirror verdict matches CI's.
const MIRROR_REPOSITORY_VARIABLES = ['EVB_ANDROID_TRUSTED_OTA_KEYS', 'EVB_ANDROID_SIGNING_CERT_SHA256'];

/** @param {string} version */
const REQUIRED_ASSETS = (version) => [
    `EVB-Viewer-${version}-arm64.dmg`,
    `EVB-Viewer-${version}-arm64.zip`,
    'latest-mac.yml',
    `EVB-Viewer-${version}-x64-setup.exe`,
    `EVB-Viewer-${version}-arm64-setup.exe`,
    'latest-win-x64.yml',
    'latest-win-arm64.yml',
    `EVB-Viewer-${version}-amd64.deb`,
    `EVB-Viewer-${version}-arm64.deb`,
    `EVB-Viewer-${version}-win-x64-provenance.json`,
    `EVB-Viewer-${version}-win-arm64-provenance.json`,
    'SHA256SUMS',
];

/** @typedef {(command: string, args: string[], options?: object) => string} TCommandRunner */
/** @param {string} tag @param {{runCommand?: TCommandRunner, listWorkflowRunsFn?: typeof listWorkflowRuns, env?: NodeJS.ProcessEnv, verifyMirrorObjectsFn?: typeof verifyMirrorObjects}} [deps] */
export async function summarizeReleaseStatus(
    tag,
    { runCommand = run, listWorkflowRunsFn = listWorkflowRuns, env = process.env, verifyMirrorObjectsFn = verifyMirrorObjects } = {},
) {
    const channel = isReleaseTagForChannel(tag, 'nightly') ? 'nightly' : 'stable';
    if (!isReleaseTagForChannel(tag, channel)) {
        throw new Error(`Expected a release tag such as v1.2.3, received "${tag}"`);
    }
    const version = tag.slice(1);
    const release = JSON.parse(runCommand('gh', ['release', 'view', tag, '--json', 'isDraft,isPrerelease,publishedAt,assets,tagName']));
    /** @type {{name?: unknown}[]} */
    const releaseAssets = release.assets ?? [];
    const assetNames = releaseAssets.map((asset) => asset.name);
    const assets = assetNames.filter((name) => typeof name === 'string').sort();
    const androidAssets = assets.filter((name) => /^EVB-Viewer-.+-android-/u.test(name));
    const requireAndroid = channel === 'nightly' || androidAssets.length > 0;
    const required = REQUIRED_ASSETS(version);
    if (requireAndroid) {
        required.push(...Object.values(androidAssetNames(tag)));
    }
    const missing = required.filter((name) => !assets.includes(name));
    const runs = listWorkflowRunsFn('release.yml', { runCommand });
    // `Release v1.2.3` only: a substring would also take `Release v1.2.30`.
    const title = `${channel === 'nightly' ? 'Nightly' : 'Release'} ${tag}`;
    const workflow = runs.find((item) => item.displayTitle === title) ?? null;
    let mirror = 'not checked';
    try {
        const mirrorEnv = { ...env };
        if (channel === 'nightly') {
            const latest = JSON.parse(runCommand('gh', ['api', 'repos/{owner}/{repo}/releases/latest']));
            if (!isReleaseTagForChannel(latest.tag_name, 'stable') || latest.draft !== false || latest.prerelease !== false) {
                throw new Error('GitHub latest is not a published stable release');
            }
        }
        for (const name of MIRROR_REPOSITORY_VARIABLES) {
            mirrorEnv[name] = env[name] || runCommand('gh', ['variable', 'get', name]).trim();
        }
        await verifyMirrorObjectsFn({
            tag,
            channel,
            requireAndroid,
            env: mirrorEnv,
        });
        mirror = `matches ${tag}`;
    } catch (error) {
        mirror = `error: ${error instanceof Error ? error.message : String(error)}`;
    }
    const isPublic =
        release.isDraft === false &&
        release.tagName === tag &&
        (channel === 'nightly' ? release.isPrerelease === true && Boolean(release.publishedAt) : release.isPrerelease !== true) &&
        (!requireAndroid || androidAssets.length === Object.keys(androidAssetNames(tag)).length);
    const mirrorOk = mirror === `matches ${tag}`;
    const complete = isPublic && missing.length === 0 && mirrorOk;
    const state = complete ? 'complete' : release.isDraft ? 'in-progress' : missing.length ? 'blocked' : 'in-progress';
    return {
        assets,
        complete,
        isDraft: release.isDraft === true,
        missing,
        mirror,
        publishedAt: release.publishedAt ?? null,
        state,
        tag,
        workflow,
    };
}

/** @param {Awaited<ReturnType<typeof summarizeReleaseStatus>>} status */
export function formatReleaseStatus(status) {
    return (
        [
            `Release status: ${status.tag}`,
            `state: ${status.state}`,
            `release: ${status.isDraft ? 'draft' : 'public'}${status.publishedAt ? `, published_at=${status.publishedAt}` : ''}`,
            `assets present: ${status.assets.length ? status.assets.join(', ') : '(none)'}`,
            `required assets: ${status.missing.length ? `missing ${status.missing.join(', ')}` : 'complete'}`,
            `release workflow: ${status.workflow ? `${status.workflow.status}, ${status.workflow.conclusion ?? 'pending'}, ${status.workflow.url ?? ''}` : 'not found'}`,
            `mirror: ${status.mirror}`,
        ].join('\n') + '\n'
    );
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url))) {
    // `pnpm run release:status -- <tag>` forwards the separator.
    const args = process.argv[2] === '--' ? process.argv.slice(3) : process.argv.slice(2);
    const tag = args.length === 1 ? args[0]?.trim() : undefined;
    if (!tag) {
        throw new Error('Usage: release-status.mjs <release tag>');
    }
    try {
        const status = await summarizeReleaseStatus(tag);
        process.stdout.write(formatReleaseStatus(status));
        if (!status.complete) {
            process.exitCode = 1;
        }
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
