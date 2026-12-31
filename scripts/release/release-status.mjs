#!/usr/bin/env node

import { createHash } from 'node:crypto';
import { getCliErrorMessage } from '../lib/cli-error.mjs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { listWorkflowRuns } from './github-workflow-run.mjs';
import { run } from './command-runner.mjs';
import { androidAssetNames } from './androidReleaseArtifacts.mjs';
import { macOnlyMarker, nativeMarkerFile } from './desktopReleaseFiles.mjs';
import { requiredDesktopFiles } from './nativeArtifacts.ts';
import { parseChecksumManifest } from './release-checksums.mjs';
import { MAC_ONLY_MARKER, isReleaseTagForChannel } from './releaseTag.mjs';
import { verifyMirrorObjects } from './verifyReleaseMirror.mjs';

const CHECKSUM_FILENAME = 'SHA256SUMS';

// The release workflow reads these public pins from repository variables; a local
// status check fetches the same values so its mirror verdict matches CI's.
const MIRROR_REPOSITORY_VARIABLES = ['EVB_ANDROID_TRUSTED_OTA_KEYS', 'EVB_ANDROID_SIGNING_CERT_SHA256'];

/** @typedef {(command: string, args: string[], options?: object) => string} TCommandRunner */

/**
 * The files the release was built with. Its assets cannot tell that: a lost
 * group, such as the whole Android package, would look like one that was never
 * ordered.
 * @param {string} tag @param {string[]} assets @param {TCommandRunner} runCommand
 */
function recordedFiles(tag, assets, runCommand) {
    if (!assets.includes(CHECKSUM_FILENAME)) {
        return [];
    }
    const text = runCommand('gh', ['release', 'download', tag, '--pattern', CHECKSUM_FILENAME, '--output', '-']);
    // The runner trims the last newline, which the parser asks for.
    return parseChecksumManifest(`${text.trimEnd()}\n`);
}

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
    /** @type {{name?: unknown, digest?: string}[]} */
    const releaseAssets = release.assets ?? [];
    const assetNames = releaseAssets.map((asset) => asset.name);
    const assets = assetNames.filter((name) => typeof name === 'string').sort();
    const androidAssets = assets.filter((name) => /^EVB-Viewer-.+-android-/u.test(name));
    const sums = recordedFiles(tag, assets, runCommand);
    const recorded = sums.map(({ name }) => name);
    const mac = channel === 'stable' && recorded.includes(MAC_ONLY_MARKER);
    const androidFiles = Object.values(androidAssetNames(tag));
    const requireAndroid = channel === 'nightly' || androidFiles.some((name) => assets.includes(name) || recorded.includes(name));
    const desktop = requiredDesktopFiles(version, mac ? 'mac' : 'all');
    const required = new Set([...desktop, CHECKSUM_FILENAME, ...(requireAndroid ? androidFiles : []), ...recorded]);
    // The archived Android Nightlies predate the native desktop marker.
    if (channel === 'nightly') {
        required.delete(nativeMarkerFile);
    }
    const missing = [...required].filter((name) => !assets.includes(name));
    const runs = listWorkflowRunsFn('release.yml', { runCommand });
    // `Release v1.2.3` only: a substring would also take `Release v1.2.30`.
    const title = `${channel === 'nightly' ? 'Nightly' : 'Release'} ${tag}`;
    const workflow = runs.find((item) => item.displayTitle === title) ?? null;
    let mirror = 'not checked';
    try {
        const mirrorEnv = { ...env };
        let common;
        if (mac) {
            const expected = desktop.sort().join('\n');
            if (
                recorded.slice().sort().join('\n') !== expected ||
                assets.filter((name) => name !== CHECKSUM_FILENAME).join('\n') !== expected
            ) {
                throw new Error('Unexpected Mac-only release files');
            }
            const text = runCommand('gh', ['release', 'download', tag, '--pattern', MAC_ONLY_MARKER, '--output', '-']).trimEnd() + '\n';
            const marker = JSON.parse(text);
            if (
                macOnlyMarker(version, marker.commit, marker.common) !== text ||
                createHash('sha256').update(text).digest('hex') !== sums.find(({ name }) => name === MAC_ONLY_MARKER)?.sha256 ||
                !sums.every(({ name, sha256 }) => releaseAssets.find((asset) => asset.name === name)?.digest === 'sha256:' + sha256)
            ) {
                throw new Error('Mac-only release binding or GitHub digest differs');
            }
            common = marker.common;
        }
        if (channel === 'nightly' || mac) {
            const latest = JSON.parse(runCommand('gh', ['api', 'repos/{owner}/{repo}/releases/latest']));
            if (
                (mac && latest.tag_name !== common) ||
                !isReleaseTagForChannel(latest.tag_name, 'stable') ||
                latest.draft !== false ||
                latest.prerelease !== false
            ) {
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
            ...(mac ? { common, sums } : {}),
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
