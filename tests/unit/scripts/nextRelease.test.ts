import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, truncateSync, writeFileSync, mkdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import * as v from 'valibot';
import { stringify } from 'yaml';
import {
    assertNoLiveReleaseInFlight,
    buildNext,
    expectedNextAssetNames,
    findOpenGithubAutoMergePrs,
    nextVersion,
    planNext,
    publishNextRelease,
    readFailedTests,
    startPlatformBreakpointIfNeeded,
} from '@scripts/release/cut-next.mjs';
import { compareSemverTags, parseNightlyTag } from '@scripts/release/releaseTag.mjs';
import { nativeInstallerNames, nativeMatrix, nativeTargets, stageNativeLeg, type TNativePlatforms } from '@scripts/release/nativeArtifacts';
import { shippedUpdaterLimits } from '@scripts/release/desktopReleaseFiles.mjs';
import { verifyNativeFeed } from '@scripts/release/nativeFeed';
import { draftNext } from '@scripts/release/publish-next.mjs';

const sha = 'a'.repeat(40);
const date = new Date('2026-12-21T00:01:00Z');
const version = '0.1.636-nightly.20261220.2';
const tag = 'next-v' + version;

function repository(gates = 'success', options: { nextTags?: string[]; tagShas?: Record<string, string>; releases?: string[] } = {}) {
    const nextTags = options.nextTags ?? [];
    const tagShas = options.tagShas ?? {};
    const releases = options.releases ?? ['next-v0.1.636-nightly.20261220.1'];
    return (command: string, args: string[]) => {
        const line = [command, ...args].join(' ');
        if (line.startsWith('git tag --list next-') || line.startsWith('git tag --list native-')) {
            return nextTags.join('\n');
        }
        if (line.startsWith('git tag --list v')) {
            return 'v0.1.635\nv' + version;
        }
        if (line.startsWith('git rev-parse --verify ')) {
            const ref = args[2] ?? '';
            const tagName = ref.replace(/\^\{commit\}$/u, '');
            if (tagName in tagShas) {
                return tagShas[tagName]!;
            }
            return sha;
        }
        if (line.startsWith('git rev-parse')) {
            return sha;
        }
        if (line.startsWith('git fetch') || line.startsWith('git merge-base')) {
            return '';
        }
        if (line.includes('/releases?per_page')) {
            return releases.join('\n');
        }
        if (line.includes('workflows/release.yml/runs')) {
            return '90\tv' + version + '\n91\tv' + version;
        }
        if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
            return JSON.stringify({
                workflow_runs: [{ id: 85, head_branch: 'main', head_sha: sha, event: 'push', conclusion: 'success' }],
            });
        }
        if (line.includes('/85/jobs?')) {
            return gates;
        }
        throw new Error(line);
    };
}

async function stage(root: string, platforms?: TNativePlatforms) {
    const identity = platforms ? 'native-nightly' : 'nightly';
    const source = join(root, 'input');
    mkdirSync(source);
    mkdirSync(join(root, 'legs'));
    for (const [name, target] of Object.entries(nativeTargets(platforms ?? 'all'))) {
        const { primary, other } = nativeInstallerNames(target, version, identity);
        const url = target.platform === 'darwin' ? other[0] : primary;
        if (!url) {
            throw new Error('Missing update payload');
        }
        const data = Buffer.from(url);
        const sha512 = createHash('sha512').update(data).digest('base64');
        const feed = stringify({
            version,
            ...(platforms && target.platform === 'win32' && { minimumSystemVersion: '10.0.17134' }),
            path: url,
            sha512,
            files: [{ url, sha512, size: data.length }],
            releaseDate: date.toISOString(),
        });
        for (const file of [primary, ...other]) {
            writeFileSync(join(source, file), file.endsWith('.yml') ? feed : file);
        }
        const leg = join(root, 'legs', (platforms ? 'native-' : 'next-') + name + (name === 'win-x64' ? '-2' : '-1'));
        await stageNativeLeg(target, { version, identity, commit: sha }, source, leg);
        await verifyNativeFeed(target, version, leg, identity);
    }
}

function github(fault = '', options: { initialTagSha?: string | null; platforms?: TNativePlatforms } = {}) {
    const tag = (options.platforms ? 'native-v' : 'next-v') + version;
    const files: Array<{ name: string; size: number; digest: string; state: string }> = [];
    let tagSha: string | null = options.initialTagSha ?? null;
    let tagCreates = 0;
    let created = false;
    const draft = true;
    let patched = false;
    let reads = 0;
    const execute = (command: string, args: string[]) => {
        expect(command).toBe('gh');
        if (args.includes('repos/{owner}/{repo}/git/refs')) {
            expect(args).toContain('ref=refs/tags/' + tag);
            expect(args).toContain('sha=' + sha);
            tagCreates++;
            tagSha = sha;
            return '';
        }
        if (args.includes('repos/{owner}/{repo}/releases')) {
            expect(args).toEqual(
                expect.arrayContaining([
                    'POST',
                    'draft=true',
                    'prerelease=true',
                    'make_latest=false',
                    'tag_name=' + tag,
                    'target_commitish=' + sha,
                ]),
            );
            created = true;
            return JSON.stringify({ id: 101 });
        }
        if (args[0] === 'release') {
            expect(created && draft).toBe(true);
            expect(args.slice(1, 3)).toEqual(['upload', tag]);
            const paths = args.slice(3);
            expect(paths).toHaveLength(options.platforms === 'mac' ? 3 : 9);
            for (const file of paths) {
                const name = basename(file);
                expect(name).toMatch(options.platforms ? /^(?:EVB-Viewer-\d|native-nightly-)/u : /^(?:EVB-Viewer-Next-|next-)/u);
                const bytes = readFileSync(file);
                const digest = 'sha256:' + createHash('sha256').update(bytes).digest('hex');
                files.push({ name, size: bytes.length, digest, state: 'uploaded' });
            }
            return '';
        }
        if (args.includes('PATCH')) {
            patched = true;
            throw new Error('draftNext must not PATCH the draft release to public');
        }
        if (args.includes('repos/{owner}/{repo}/git/ref/tags/' + tag)) {
            if (created && fault === 'ref') {
                return JSON.stringify({ ref: 'refs/tags/' + tag, object: { type: 'commit', sha: '0'.repeat(40) } });
            }
            if (tagSha === null) {
                throw new Error('gh: Not Found (HTTP 404)');
            }
            return JSON.stringify({ ref: 'refs/tags/' + tag, object: { type: 'commit', sha: tagSha } });
        }
        expect(args).toContain('repos/{owner}/{repo}/releases/101');
        reads++;
        const assets = files.map((file) => (fault === 'digest' ? { ...file, digest: null } : file));
        if (fault === 'missing') {
            assets.pop();
        }
        return JSON.stringify({ id: 101, target_commitish: sha, draft, prerelease: fault !== 'visibility', tag_name: tag, assets });
    };
    return { execute, state: () => ({ created, draft, patched, reads, tagCreates }) };
}

function makeManifestFiles(targetVersion: string, platforms?: TNativePlatforms) {
    return expectedNextAssetNames(targetVersion, platforms ? 'native' : 'next', platforms).map((name, index) => ({
        name,
        size: 1_000 + index,
        digest: 'sha256:' + createHash('sha256').update(name).digest('hex'),
    }));
}

interface IJobFixture {
    id?: number;
    name: string;
    status: string;
    conclusion: string | null;
}

const macJob = 'Desktop Native & Package Dry-Run (macOS)';
const macParts = [1, 2, 3].map((part) => `Desktop Native Tests (macOS, part-${part})`);
const greenMac = [macJob, ...macParts].map((name, i): IJobFixture => ({ id: 20 + i, name, status: 'completed', conclusion: 'success' }));
const greenCheck: IJobFixture = {
    name: 'Start, open and save in the signed Nightly (macos-15, mac, arm64)',
    status: 'completed',
    conclusion: 'success',
};

interface IPublishFixtureOptions {
    platforms?: TNativePlatforms;
    targetVersion?: string;
    targetSha?: string;
    releaseId?: number;
    withdrawnVar?: string | null;
    tagRef?: { ref?: string; object: { type: string; sha: string } } | 'missing';
    releases?: Array<{ id: number; tag_name: string; draft: boolean; prerelease: boolean }>;
    buildRuns?: Array<{
        id: number;
        path: string;
        event: string;
        head_branch: string;
        head_sha: string;
        display_title: string;
        status: string;
        conclusion: string | null;
    }>;
    artifacts?: Array<{ id: number; name: string; expired: boolean }>;
    manifestOverride?: unknown;
    manifestRawOverride?: string;
    extraArtifactFile?: string;
    activeLiveRuns?: Array<{
        databaseId: number;
        displayTitle: string;
        event: string;
        headBranch: string;
        status: string;
        conclusion: string | null;
        url: string;
    }>;
    ciRuns?: Array<{ id: number; head_branch: string; head_sha: string; event: string; status: string; conclusion: string | null }>;
    ciGatesOk?: string;
    breakpointRuns?: Array<{
        id: number;
        head_branch: string;
        head_sha: string;
        status: string;
        conclusion: string | null;
        html_url: string;
    }>;
    breakpointJobs?: IJobFixture[];
    ciJobs?: IJobFixture[];
    buildJobs?: IJobFixture[];
    remoteReleaseFault?:
        'commit' | 'name' | 'size' | 'digest' | 'missing' | 'state' | 'draft-after-patch' | 'prerelease-after-patch' | 'tag-moved';
}

function createPublishFixture(options: IPublishFixtureOptions = {}) {
    const targetVersion = options.targetVersion ?? '0.1.638-nightly.20261223.2';
    const product = options.platforms ? 'native' : 'next';
    const targetTag = product + '-v' + targetVersion;
    const targetSha = options.targetSha ?? sha;
    const releaseId = options.releaseId ?? 494000001;
    const files = makeManifestFiles(targetVersion, options.platforms);
    const defaultManifest = {
        tag: targetTag,
        sha: targetSha,
        version: targetVersion,
        releaseId,
        files,
        ...(options.platforms && { platforms: options.platforms }),
    };

    const releases = options.releases ?? [
        { id: 493966976, tag_name: 'next-v0.1.638-nightly.20261223.1', draft: false, prerelease: true },
        { id: releaseId, tag_name: targetTag, draft: true, prerelease: true },
    ];
    const currentRelease = releases.find((item) => item.id === releaseId) ?? releases.find((item) => item.tag_name === targetTag);
    let draftState = currentRelease ? currentRelease.draft : true;
    let prereleaseState = currentRelease ? currentRelease.prerelease : true;
    let patchCalls = 0;
    let body = '';
    let tagReads = 0;

    const execute = (command: string, args: string[]) => {
        expect(command).toBe('gh');
        const line = args.join(' ');
        if (line.includes('actions/variables/NUXT_RELEASE_WITHDRAWN_TAGS')) {
            if (options.withdrawnVar == null) {
                throw new Error('gh: Not Found (HTTP 404)');
            }
            return JSON.stringify({ name: 'NUXT_RELEASE_WITHDRAWN_TAGS', value: options.withdrawnVar });
        }
        if (line.includes('git/ref/tags/' + targetTag)) {
            tagReads++;
            if (options.tagRef === 'missing') {
                throw new Error('gh: Not Found (HTTP 404)');
            }
            if (options.remoteReleaseFault === 'tag-moved' && tagReads >= 2) {
                return JSON.stringify({ ref: 'refs/tags/' + targetTag, object: { type: 'commit', sha: 'b'.repeat(40) } });
            }
            return JSON.stringify(options.tagRef ?? { ref: 'refs/tags/' + targetTag, object: { type: 'commit', sha: targetSha } });
        }
        if (line.includes('releases?per_page=100')) {
            return releases
                .map((item) => JSON.stringify(item.id === releaseId ? { ...item, draft: draftState, prerelease: prereleaseState } : item))
                .join('\n');
        }
        if (line.includes('actions/workflows/release.yml/runs?head_sha=')) {
            return JSON.stringify({
                workflow_runs: options.buildRuns ?? [
                    {
                        id: 51257974696,
                        path: '.github/workflows/release.yml',
                        event: 'workflow_dispatch',
                        head_branch: 'main',
                        head_sha: targetSha,
                        display_title: (options.platforms ? 'Native Nightly v' : 'Next v') + targetVersion,
                        status: 'completed',
                        conclusion: 'success',
                    },
                ],
            });
        }
        if (line.includes('/artifacts?per_page=100')) {
            return JSON.stringify({
                artifacts: options.artifacts ?? [{ id: 9001, name: product + '-release-' + targetVersion, expired: false }],
            });
        }
        if (args[0] === 'run' && args[1] === 'download') {
            const dirIndex = args.indexOf('--dir');
            const dir = args[dirIndex + 1];
            if (!dir) {
                throw new Error('Missing --dir in gh run download');
            }
            const manifestText = options.manifestRawOverride ?? JSON.stringify(options.manifestOverride ?? defaultManifest, null, 2) + '\n';
            writeFileSync(join(dir, product + '-release-' + targetVersion + '.json'), manifestText);
            if (options.extraArtifactFile) {
                writeFileSync(join(dir, options.extraArtifactFile), 'extra');
            }
            return '';
        }
        if (args[0] === 'run' && args[1] === 'list') {
            return JSON.stringify(options.activeLiveRuns ?? []);
        }
        if (line.includes('workflows/ci.yml/runs?head_sha=')) {
            return JSON.stringify({
                workflow_runs: options.ciRuns ?? [
                    { id: 85, head_branch: 'main', head_sha: targetSha, event: 'push', status: 'completed', conclusion: 'success' },
                ],
            });
        }
        if (line.includes('/actions/runs/85/jobs?')) {
            return line.includes('--jq')
                ? (options.ciGatesOk ?? 'success')
                : JSON.stringify({ jobs: options.ciJobs ?? [{ name: 'gates_ok', status: 'completed', conclusion: 'success' }] });
        }
        if (line.includes('/actions/runs/51257974696/jobs?')) {
            return JSON.stringify({ jobs: options.buildJobs ?? [greenCheck] });
        }
        if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=')) {
            return JSON.stringify({
                workflow_runs: options.breakpointRuns ?? [
                    {
                        id: 505,
                        head_branch: 'main',
                        head_sha: targetSha,
                        status: 'completed',
                        conclusion: 'success',
                        html_url: 'https://example/bp-505',
                    },
                ],
            });
        }
        if (line.includes('/actions/runs/505/jobs?')) {
            return JSON.stringify({
                jobs: options.breakpointJobs ?? [...greenMac, { name: 'breakpoint_ok', status: 'completed', conclusion: 'success' }],
            });
        }
        if (args.includes('PATCH') && args.includes('repos/{owner}/{repo}/releases/' + releaseId)) {
            expect(args).toEqual(expect.arrayContaining(['draft=false', 'prerelease=true', 'make_latest=false']));
            patchCalls++;
            body = args.find((arg) => arg.startsWith('body=')) ?? '';
            draftState = options.remoteReleaseFault === 'draft-after-patch';
            prereleaseState = options.remoteReleaseFault !== 'prerelease-after-patch';
            return '';
        }
        if (args.includes('repos/{owner}/{repo}/releases/' + releaseId)) {
            const assets = files.map((file, index) => ({
                ...file,
                name: options.remoteReleaseFault === 'name' && index === 0 ? 'renamed.zip' : file.name,
                size: options.remoteReleaseFault === 'size' && index === 0 ? file.size + 1 : file.size,
                digest: options.remoteReleaseFault === 'digest' && index === 0 ? 'sha256:' + '0'.repeat(64) : file.digest,
                state: options.remoteReleaseFault === 'state' && index === 0 ? 'open' : 'uploaded',
            }));
            if (options.remoteReleaseFault === 'missing') {
                assets.pop();
            }
            return JSON.stringify({
                id: releaseId,
                tag_name: targetTag,
                target_commitish: options.remoteReleaseFault === 'commit' ? 'b'.repeat(40) : targetSha,
                draft: draftState,
                prerelease: prereleaseState,
                assets,
            });
        }
        throw new Error('Unexpected gh command: ' + line);
    };

    return {
        targetVersion,
        targetTag,
        targetSha,
        releaseId,
        files,
        defaultManifest,
        execute,
        state: () => ({ patchCalls, draftState, prereleaseState }),
        body: () => body,
    };
}

describe('EVB Viewer native Nightly', () => {
    it('reserves its own slots before CI completes and sorts between adjacent stable releases', () => {
        const base = '0.2.1-nightly.20261226.';
        const slot = nextVersion('0.2.1', '20261226', ['v' + base + '99', 'next-v' + base + '99', 'native-v' + base + '9'], 'native');
        expect(slot).toBe(base + '10');
        expect(compareSemverTags('v0.2.0', 'v' + slot)).toBeLessThan(0);
        expect(compareSemverTags('v' + slot, 'v0.2.1')).toBeLessThan(0);
        expect(parseNightlyTag('native-v' + slot)).toBeNull();
        const plan = planNext({
            product: 'native',
            date,
            candidate: { sha, version, runId: '90' },
            execute: repository('in_progress', { releases: ['native-v0.1.636-nightly.20261220.1'] }),
        });
        expect(plan.tag).toBe('native-v' + version);
    });

    it.for(['mac', 'all'] as const)(
        'binds the %s draft to precisely the requested files and publishes only those bytes',
        async (platforms, { onTestFinished }) => {
            const root = mkdtempSync(join(tmpdir(), 'native-draft-'));
            onTestFinished(() => rmSync(root, { force: true, recursive: true }));
            await stage(root, platforms);
            const service = github('', { initialTagSha: sha, platforms });
            const draft = await draftNext({ product: 'native', platforms, tag: 'native-v' + version, version, sha }, root, service.execute);
            expect(draft.files).toHaveLength(platforms === 'mac' ? 3 : 9);
            expect(draft.platforms).toBe(platforms);
            expect(service.state().patched).toBe(false);
            const fixture = createPublishFixture({ platforms });
            const result = publishNextRelease(fixture.targetVersion, { product: 'native', execute: fixture.execute });
            expect(result.published).toBe(true);
            expect(fixture.state().patchCalls).toBe(1);
        },
    );

    it('never makes a changed, withdrawn or unverified draft public', () => {
        const { defaultManifest } = createPublishFixture({ platforms: 'mac' });
        const faults: IPublishFixtureOptions[] = [
            { breakpointRuns: [] },
            { buildJobs: [] },
            { withdrawnVar: defaultManifest.tag },
            { manifestOverride: { ...defaultManifest, platforms: 'all' } },
            { manifestOverride: { ...defaultManifest, version: '0.2.1-nightly.20261226.1' } },
            { manifestOverride: { ...defaultManifest, sha: 'b'.repeat(40) } },
            { remoteReleaseFault: 'commit' },
            { remoteReleaseFault: 'tag-moved' },
            { remoteReleaseFault: 'name' },
            { remoteReleaseFault: 'size' },
            { remoteReleaseFault: 'digest' },
            { remoteReleaseFault: 'missing' },
        ];
        for (const fault of faults) {
            const fixture = createPublishFixture({ ...fault, platforms: 'mac' });
            expect(() => publishNextRelease(fixture.targetVersion, { product: 'native', execute: fixture.execute })).toThrow();
            expect(fixture.state().patchCalls).toBe(0);
        }
    });

    const job = (id: number, name: string, conclusion: string | null = 'failure'): IJobFixture => ({
        id,
        name,
        status: conclusion ? 'completed' : 'in_progress',
        conclusion,
    });
    const publishMac = (options: IPublishFixtureOptions, logs: Readonly<Record<number, string>> = {}) => {
        const fixture = createPublishFixture({ platforms: 'mac', ...options });
        const publish = () =>
            publishNextRelease(fixture.targetVersion, {
                product: 'native',
                execute: fixture.execute,
                stderr: { write: () => {} },
                readLog: (id) => {
                    const log = logs[id];
                    if (log === undefined) {
                        throw new Error('No log for job ' + id);
                    }
                    return log;
                },
            });
        return { ...fixture, publish };
    };
    const windows = 'Desktop Native (x86_64-pc-windows-msvc)';

    it('publishes a Mac-only build on Linux gate + breakpoint macOS job + signed check and names skipped/red lanes', () => {
        const mac = publishMac(
            {
                breakpointRuns: [
                    {
                        id: 505,
                        head_branch: 'main',
                        head_sha: sha,
                        status: 'completed',
                        conclusion: 'success',
                        html_url: 'https://example/505',
                    },
                ],
                breakpointJobs: [
                    ...greenMac,
                    job(2, 'Desktop Native (Windows)', 'skipped'),
                    job(9, 'Desktop Native Windows Exe & Package Dry-Run', 'skipped'),
                    job(10, 'Linux Package Dry-Run', 'skipped'),
                ],
                ciJobs: [job(6, 'gates_ok', 'success'), job(8, 'Desktop Engine Tests (Linux)', 'success'), job(4, 'Lint')],
            },
            { 4: 'error: unused variable' },
        );
        expect(mac.publish().published).toBe(true);
        expect(mac.body()).toContain('Back up your work before installing.');
        expect(mac.body()).toContain('Checked on this commit: Linux gate and Linux engine tests, macOS desktop tests and package dry-run');
        expect(mac.body()).toContain('Failed on this commit:\n- Lint');
        expect(mac.body()).toContain(
            'Not run on this commit:\n- Desktop Native (Windows)\n- Desktop Native Windows Exe & Package Dry-Run\n- Linux Package Dry-Run',
        );
        expect(mac.body()).not.toContain('gates_ok');
    });

    const greenGate = job(6, 'gates_ok', 'success');
    const refusals: ReadonlyArray<readonly [string, IPublishFixtureOptions, Readonly<Record<number, string>>, RegExp]> = [
        ['an unchecked signed app', { buildJobs: [{ ...greenCheck, conclusion: 'skipped' }] }, {}, /no green job 'Start, open and save/u],
        ['a red macOS job', { breakpointJobs: [job(1, macJob)] }, {}, /No green .*macOS/u],
        ['an unfinished macOS job', { breakpointJobs: [job(1, macJob, null)] }, {}, /No green .*macOS/u],
        ['no green third macOS test part', { breakpointJobs: greenMac.slice(0, 3) }, {}, /No green .*macOS/u],
        ['a missing push CI run', { ciRuns: [] }, {}, /No green push CI job 'gates_ok'/u],
        ['a red push CI gate', { ciJobs: [job(6, 'gates_ok')] }, {}, /No green push CI job 'gates_ok'/u],
        [
            'a recovery failure on Windows',
            { breakpointJobs: [...greenMac, job(3, windows)], ciJobs: [greenGate] },
            { 3: 'test workspace::session::tests::recovery::reopens ... FAILED' },
            /recovery::reopens/u,
        ],
        [
            'a save failure in an engine lane',
            { ciJobs: [greenGate, job(3, 'Rust (other)')] },
            { 3: 'test tests::saves_twice ... FAILED' },
            /saves_twice/u,
        ],
        ['a red save lane', { ciJobs: [greenGate, job(3, 'Native PDF Save Integration')] }, { 3: '' }, /Native PDF Save/u],
        [
            'tests that stop without a name',
            { breakpointJobs: [...greenMac, job(3, windows)], ciJobs: [greenGate] },
            { 3: 'running 3155 tests\n' },
            /without naming every test/u,
        ],
        ['a red lane without a log', { breakpointJobs: [...greenMac, job(3, windows)], ciJobs: [greenGate] }, {}, /No log/u],
    ];
    it.for(refusals)('refuses a Mac-only build with %s', ([, options, logs, error]) => {
        const mac = publishMac(options, logs);
        expect(mac.publish).toThrow(error);
        expect(mac.state().patchCalls).toBe(0);
    });

    it('keeps the full gates for a build of all platforms and rejects a Mac-only breakpoint run', () => {
        const faults: IPublishFixtureOptions[] = [
            { ciGatesOk: 'failure' },
            { breakpointJobs: greenMac },
            {
                breakpointJobs: [
                    ...greenMac,
                    job(2, 'Desktop Native (Windows)', 'skipped'),
                    { name: 'breakpoint_ok', status: 'completed', conclusion: 'success' },
                ],
            },
        ];
        for (const fault of faults) {
            const all = publishMac({ ...fault, platforms: 'all' });
            expect(all.publish).toThrow();
            expect(all.state().patchCalls).toBe(0);
        }

        const dispatched: string[][] = [];
        const dispatchOnly = (_command: string, args: string[]) => {
            if (args.includes('workflow') && args.includes('run')) {
                dispatched.push(args);
                return '';
            }
            if (args.some((arg) => arg.includes('workflows/platform-breakpoint.yml/runs'))) {
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 505,
                            head_branch: 'main',
                            head_sha: sha,
                            status: 'completed',
                            conclusion: 'success',
                            html_url: 'https://example/505',
                        },
                    ],
                });
            }
            return JSON.stringify({
                jobs: [
                    ...greenMac,
                    job(2, 'Desktop Native (Windows)', 'skipped'),
                    { name: 'breakpoint_ok', status: 'completed', conclusion: 'success' },
                ],
            });
        };
        expect(
            startPlatformBreakpointIfNeeded({ sha, platform: 'mac', runCommand: dispatchOnly, stderr: { write: () => {} } })
                .breakpointStatus,
        ).toBe('green');
        expect(
            startPlatformBreakpointIfNeeded({ sha, platform: 'all', runCommand: dispatchOnly, stderr: { write: () => {} } })
                .breakpointStatus,
        ).toBe('dispatched');
        expect(dispatched).toEqual([['workflow', 'run', 'platform-breakpoint.yml', '--ref', 'main']]);
        const emptyDispatch: string[][] = [];
        const emptyRuns = (_command: string, args: string[]) => {
            if (args.includes('workflow') && args.includes('run')) {
                emptyDispatch.push(args);
                return '';
            }
            return JSON.stringify({ workflow_runs: [] });
        };
        expect(
            startPlatformBreakpointIfNeeded({ sha, platform: 'mac', runCommand: emptyRuns, stderr: { write: () => {} } }).breakpointStatus,
        ).toBe('dispatched');
        expect(emptyDispatch).toEqual([['workflow', 'run', 'platform-breakpoint.yml', '--ref', 'main', '-f', 'platform=mac']]);
    });

    describe('failed tests in a job log', () => {
        const recovery = 'workspace::session::tests::recovery::linked_review_paragraphs_reopen_with_both_corrections';
        const slice = 'pdf_source::viewer::slice_tests::shared_scans_keep_resources_for_selected_appearances_and_live_edits';
        // From run 51981755075: one test printed before the verdict of another.
        const interleaved = [
            '2026-12-26T17:43:21.0000000Z running 3159 tests',
            `2026-12-26T17:43:53.0237164Z test workspace::session::tests::recovery::move_drill_child ... test ${recovery} ... FAILED`,
            '2026-12-26T17:47:27.2576718Z failures:',
            '2026-12-26T17:47:27.2577362Z ---- ' + recovery + ' stdout ----',
            '2026-12-26T17:47:27.2586056Z failures:',
            '2026-12-26T17:47:27.2586781Z     ' + recovery,
            '2026-12-26T17:47:27.2587425Z ',
            '2026-12-26T17:47:27.2588061Z test result: FAILED. 2975 passed; 1 failed; 183 ignored; 0 measured; 0 filtered out; finished in 777.71s',
        ];
        // From job 160638533479. Nextest repeats the libtest output of the test.
        const nextest = [
            '2026-12-26T13:48:52.0000000Z     Starting 1295 tests across 14 binaries (1 test skipped)',
            `2026-12-26T13:49:06.6613782Z         FAIL [   0.016s] ( 328/1295) evb-pdf-page-ops ${slice}`,
            '2026-12-26T13:49:06.6615225Z     running 1 test',
            `2026-12-26T13:49:06.6615890Z     test ${slice} ... FAILED`,
            '2026-12-26T13:49:06.6617026Z     failures:',
            '2026-12-26T13:49:06.6617551Z         ' + slice,
            '2026-12-26T13:49:06.6618442Z     test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 931 filtered out; finished in 0.01s',
            '2026-12-26T13:49:17.8837216Z      Summary [  25.508s] 331/1295 tests run: 330 passed, 1 failed, 1 skipped',
            `2026-12-26T13:49:17.8838178Z         FAIL [   0.016s] ( 328/1295) evb-pdf-page-ops ${slice}`,
        ];

        it('names a failure behind the output of another test', () => {
            expect(readFailedTests(interleaved.join('\n'))).toEqual({ failed: [recovery], stopped: false, unfinished: '' });
            const torn = interleaved.with(1, `test ${recovery} ... test a::b ... ok`).toSpliced(2, 0, 'FAILED');
            expect(readFailedTests(torn.join('\n')).failed).toEqual([recovery]);
        });

        it('reports more counted than named failures as stopped', () => {
            const two = interleaved.map((line) => line.replace('1 failed', '2 failed')).join('\n');
            expect(readFailedTests(two)).toMatchObject({ failed: [recovery], stopped: true });
        });

        it('reads nextest and says how many tests ran', () => {
            const expected = { failed: ['evb-pdf-page-ops ' + slice], stopped: false, unfinished: '331 of 1295 tests ran' };
            expect(readFailedTests(nextest.join('\n'))).toEqual(expected);
            expect(readFailedTests(nextest.slice(0, 2).join('\n')).stopped).toBe(true);
        });

        it.for(['SIGABRT', 'TIMEOUT'])('blocks a save test that ended with %s', (status) => {
            const log = `Starting 2 tests across 1 binary\n     ${status} [   1.200s] (2/2) evb-pdf-page-ops tests::saves_twice\n`;
            const summary = `Summary [   1.300s] 2 tests run: 1 passed, 1 ${status === 'TIMEOUT' ? 'timed out' : 'failed'}, 0 skipped\n`;
            expect(readFailedTests(log + summary)).toEqual({
                failed: ['evb-pdf-page-ops tests::saves_twice'],
                stopped: false,
                unfinished: '',
            });
            expect(publishMac({ ciJobs: [greenGate, job(3, 'Rust (pdf-page-ops)')] }, { 3: log + summary }).publish).toThrow(
                /saves_twice/u,
            );
        });

        it('blocks a Rust lane that was killed', () => {
            const log = 'Starting 1295 tests across 14 binaries\n';
            expect(publishMac({ ciJobs: [greenGate, job(3, 'Rust (engine)')] }, { 3: log }).publish).toThrow(/without naming every test/u);
        });

        it('sees a crashed test program beside a named failure', () => {
            const crash = "process didn't exit successfully: `x.exe` (exit code: 0xc0000409, STATUS_STACK_BUFFER_OVERRUN)";
            expect(readFailedTests([...interleaved, crash].join('\n'))).toMatchObject({ failed: [recovery], stopped: true });
        });
    });
});

describe('EVB Viewer Next delivery', () => {
    it('reserves attempts and drafts independently of Electron and supports a midnight rollover', () => {
        expect(nextVersion('0.1.636', '20261220', ['v' + version, 'v0.1.636-nightly.20261220.9'])).toBe('0.1.636-nightly.20261220.1');
        expect(nextVersion('0.1.636', '20261221', [tag])).toBe('0.1.636-nightly.20261221.1');
        expect(() => nextVersion('0.1.636', '20261219', [tag])).toThrow(/newer/u);
        expect(() => nextVersion('0.1.636', '20261220', ['next-v0.1.636-nightly.20261220.99'])).toThrow(/exhausted/u);
        const candidate = { sha, version, runId: '90' };
        expect(planNext({ date, candidate, execute: repository() })).toEqual({ tag, version, sha, ci: 85 });
        expect(() => planNext({ date, candidate: { ...candidate, runId: '91' }, execute: repository() })).toThrow(/reserved/u);
        expect(() => planNext({ date, candidate, execute: repository('failure') })).toThrow(/gates_ok/u);
        expect(() => planNext({ date, candidate: { ...candidate, version: '0.1.636-nightly.20261222.1' }, execute: repository() })).toThrow(
            /date/u,
        );
        expect(nextVersion('0.1.636', '20261220', ['next-v0.1.636-nightly.20261220.1', 'next-v0.1.636-nightly.20261220.2'])).toBe(
            '0.1.636-nightly.20261220.3',
        );
        expect(() => planNext({ date, candidate, execute: repository('success', { nextTags: [tag], tagShas: { [tag]: sha } }) })).toThrow(
            /reserved/u,
        );
        expect(
            planNext({
                date,
                candidate,
                allowReservedTag: true,
                execute: repository('success', { nextTags: [tag], tagShas: { [tag]: sha } }),
            }),
        ).toEqual({ tag, version, sha, ci: 85 });
        expect(() =>
            planNext({
                date,
                candidate,
                allowReservedTag: true,
                execute: repository('success', { nextTags: [tag], tagShas: { [tag]: 'b'.repeat(40) } }),
            }),
        ).toThrow(/points to/u);
        expect(() =>
            planNext({
                date,
                candidate,
                allowReservedTag: true,
                execute: repository('success', {
                    nextTags: [tag],
                    tagShas: { [tag]: sha },
                    releases: ['next-v0.1.636-nightly.20261220.1', tag],
                }),
            }),
        ).toThrow(/reserved/u);
    });

    it('refuses cross-architecture feeds, wrong bytes and unbound inputs before contacting GitHub', async ({ onTestFinished }) => {
        const root = mkdtempSync(join(tmpdir(), 'next-matrix-'));
        onTestFinished(() => rmSync(root, { force: true, recursive: true }));
        await stage(root);
        const x64 = join(root, 'legs/next-win-x64-2');
        const other = readFileSync(join(root, 'input/next-win-arm64.yml'));
        writeFileSync(join(x64, 'next-win-x64.yml'), other);
        await expect(verifyNativeFeed(nativeMatrix['win-x64'], version, x64)).rejects.toThrow();
        const mac = join(root, 'legs/next-mac-arm64-1');
        writeFileSync(join(mac, 'EVB-Viewer-Next-' + version + '-arm64.zip'), 'different');
        await expect(verifyNativeFeed(nativeMatrix['mac-arm64'], version, mac)).rejects.toThrow();
        const service = github();
        await expect(draftNext({ tag, sha, version }, root, service.execute)).rejects.toThrow(/Mismatched/u);
        expect(service.state().created).toBe(false);
    });

    it.for(['digest', 'missing', 'ref', 'visibility', ''])(
        'stops at a verified draft release and writes the manifest artifact without PATCHing, fault "%s"',
        async (fault, { onTestFinished }) => {
            const root = mkdtempSync(join(tmpdir(), 'next-draft-'));
            onTestFinished(() => rmSync(root, { force: true, recursive: true }));
            await stage(root);
            const service = github(fault);
            const staged = draftNext({ tag, sha, version }, root, service.execute);
            if (fault) {
                await expect(staged).rejects.toThrow(/Next (?:release|tag)/u);
                expect(service.state()).toEqual({ created: true, draft: true, patched: false, reads: 1, tagCreates: 1 });
            } else {
                const result = await staged;
                expect(result.files).toHaveLength(9);
                expect(result.releaseId).toBe(101);
                expect(result.version).toBe(version);
                expect(service.state()).toEqual({ created: true, draft: true, patched: false, reads: 1, tagCreates: 1 });
                const written = JSON.parse(readFileSync(join(root, `next-release-${version}.json`), 'utf8'));
                expect(written).toEqual({
                    tag,
                    sha,
                    version,
                    releaseId: 101,
                    files: result.files,
                });
                expect(Object.keys(written.files[0]).sort()).toEqual(['digest', 'name', 'size']);
            }
        },
    );

    it('handles absent, same-SHA reserved, and mismatched-SHA existing tags in draftNext', async ({ onTestFinished }) => {
        const rootAbsent = mkdtempSync(join(tmpdir(), 'next-tag-absent-'));
        const rootSame = mkdtempSync(join(tmpdir(), 'next-tag-same-'));
        const rootWrong = mkdtempSync(join(tmpdir(), 'next-tag-wrong-'));
        onTestFinished(() => {
            rmSync(rootAbsent, { force: true, recursive: true });
            rmSync(rootSame, { force: true, recursive: true });
            rmSync(rootWrong, { force: true, recursive: true });
        });
        await Promise.all([stage(rootAbsent), stage(rootSame), stage(rootWrong)]);

        const absentService = github('', { initialTagSha: null });
        const absentResult = await draftNext({ tag, sha, version }, rootAbsent, absentService.execute);
        expect(absentResult.files).toHaveLength(9);
        expect(absentService.state()).toEqual({ created: true, draft: true, patched: false, reads: 1, tagCreates: 1 });

        const sameService = github('', { initialTagSha: sha });
        const sameResult = await draftNext({ tag, sha, version }, rootSame, sameService.execute);
        expect(sameResult.files).toHaveLength(9);
        expect(sameService.state()).toEqual({ created: true, draft: true, patched: false, reads: 1, tagCreates: 0 });

        const wrongService = github('', { initialTagSha: 'f'.repeat(40) });
        await expect(draftNext({ tag, sha, version }, rootWrong, wrongService.execute)).rejects.toThrow(/different commit/u);
        expect(wrongService.state()).toEqual({ created: false, draft: true, patched: false, reads: 0, tagCreates: 0 });
    });

    it('starts platform-breakpoint in parallel without waiting, enforces the two-phase freeze, and ends FREEZE OVER when the draft is ready', async () => {
        const expectedVersion = '0.1.636-nightly.20261221.1';
        let ciPolls = 0;
        let breakpointDispatched = false;
        let breakpointRunPolls = 0;
        let gatePolls = 0;
        let dispatchedArgs: string[] | null = null;
        const execute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.startsWith('git show ' + sha + ':scripts/ci/lanes.ts')) {
                return "export const CI_POLICY_MODE: TCiPolicyMode = 'desktop-focus';\n";
            }
            if (line.startsWith('git tag --list next-')) {
                return '';
            }
            if (line.startsWith('git tag --list v')) {
                return 'v0.1.635\nv' + version;
            }
            if (line.startsWith('git rev-parse --verify')) {
                return 'b'.repeat(40);
            }
            if (line.startsWith('git rev-parse')) {
                return sha;
            }
            if (line.startsWith('git diff --numstat')) {
                return '1\t0\tdesktop/src/main.rs';
            }
            if (line.startsWith('git fetch') || line.startsWith('git merge-base')) {
                return '';
            }
            if (line.startsWith('gh run list --workflow release.yml')) {
                return '[]';
            }
            if (line.startsWith('gh pr list --state open --base main')) {
                return JSON.stringify([
                    {
                        number: 2810,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2810',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2812,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2812',
                        autoMergeRequest: null,
                        files: [{ path: '.github/workflows/ci.yml' }],
                    },
                    {
                        number: 2813,
                        url: 'https://github.com/evb0110/evb-viewer/pull/2813',
                        autoMergeRequest: { enabledAt: '2026-12-21T19:00:00Z' },
                        files: [{ path: 'desktop/src/main.rs' }],
                    },
                ]);
            }
            if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=' + sha)) {
                breakpointRunPolls++;
                return JSON.stringify({ workflow_runs: [] });
            }
            if (line.startsWith('gh workflow run platform-breakpoint.yml --ref main')) {
                breakpointDispatched = true;
                return '';
            }
            if (line.includes('workflows/release.yml/runs?event=workflow_dispatch')) {
                return JSON.stringify({
                    workflow_runs: dispatchedArgs
                        ? [{ id: 777, head_sha: sha, display_title: 'Next v' + expectedVersion, html_url: 'https://example/777' }]
                        : [],
                });
            }
            if (line.includes('workflows/release.yml/runs?per_page=100')) {
                return '90\tv' + version;
            }
            if (line.includes('workflows/release.yml/runs?per_page=20')) {
                return JSON.stringify({ workflow_runs: [] });
            }
            if (line.includes('/releases?per_page')) {
                return 'next-v0.1.636-nightly.20261220.1';
            }
            if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
                ciPolls++;
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 85,
                            head_branch: 'main',
                            head_sha: sha,
                            event: 'push',
                            status: ciPolls >= 2 ? 'completed' : 'in_progress',
                            conclusion: ciPolls >= 2 ? 'success' : null,
                            html_url: 'https://example/85',
                        },
                    ],
                });
            }
            if (line.includes('/85/jobs?')) {
                return 'success';
            }
            if (line.startsWith('gh workflow run release.yml')) {
                dispatchedArgs = args;
                return '';
            }
            if (line.includes('/777/jobs?')) {
                gatePolls++;
                return JSON.stringify({
                    jobs: [
                        {
                            name: 'Validate release target and credentials',
                            status: gatePolls >= 2 ? 'completed' : 'in_progress',
                            conclusion: gatePolls >= 2 ? 'success' : null,
                        },
                        ...(gatePolls >= 2
                            ? [
                                  {
                                      name: 'Reserve EVB Viewer Next tag',
                                      status: gatePolls >= 3 ? 'completed' : 'in_progress',
                                      conclusion: gatePolls >= 3 ? 'success' : null,
                                  },
                                  {
                                      name: 'EVB Viewer Next package (ubuntu-22.04, x64)',
                                      status: gatePolls >= 4 ? 'completed' : 'in_progress',
                                      conclusion: gatePolls >= 4 ? 'success' : null,
                                  },
                              ]
                            : []),
                        ...(gatePolls >= 4
                            ? [
                                  {
                                      name: 'Verify and draft EVB Viewer Next',
                                      status: gatePolls >= 5 ? 'completed' : 'in_progress',
                                      conclusion: gatePolls >= 5 ? 'success' : null,
                                  },
                              ]
                            : []),
                    ],
                });
            }
            throw new Error('Unexpected command: ' + line);
        };
        const stderrLines: string[] = [];
        let now = 0;
        const result = await buildNext({
            execute,
            date,
            pollIntervalMs: 5_000,
            nowFn: () => now,
            sleepFn: async (ms) => {
                now += ms;
            },
            stderr: { write: (chunk) => stderrLines.push(chunk) },
        });
        expect(breakpointDispatched).toBe(true);
        // Queried once before dispatch; never polled or waited for completion.
        expect(breakpointRunPolls).toBe(1);
        expect(dispatchedArgs).toEqual([
            'workflow',
            'run',
            'release.yml',
            '--ref',
            'main',
            '-f',
            'channel=nightly',
            '-f',
            'publish_next=true',
            '-f',
            'candidate_sha=' + sha,
            '-f',
            'version=' + expectedVersion,
        ]);
        expect(gatePolls).toBe(5);
        expect(result).toEqual({
            sha,
            version: expectedVersion,
            tag: 'next-v' + expectedVersion,
            ci: 85,
            breakpointStatus: 'dispatched',
            dispatched: true,
            appMergesOk: true,
            freezeOver: true,
            releaseRunId: 777,
            releaseUrl: 'https://example/777',
            gateConclusion: 'success',
            tagReserved: true,
            draftConclusion: 'success',
            draftReady: true,
        });
        const joinedStderr = stderrLines.join('');
        const appMergesIdx = joinedStderr.indexOf(
            'APP MERGES OK: next-v' +
                expectedVersion +
                ' validated and reserved on ' +
                sha +
                ' (release run 777); .github/ changes stay frozen until the draft is ready.',
        );
        const freezeOverIdx = joinedStderr.indexOf(
            'FREEZE OVER: next-v' + expectedVersion + ' draft ready on ' + sha + ' (release run 777).',
        );
        expect(appMergesIdx).toBeGreaterThanOrEqual(0);
        expect(freezeOverIdx).toBeGreaterThan(appMergesIdx);
        expect(joinedStderr).toContain(
            'WARNING: Open PR(s) touching .github/ have auto-merge enabled (pause auto-merge so they cannot merge before the draft is ready): #2810 (https://github.com/evb0110/evb-viewer/pull/2810)',
        );
        expect(joinedStderr).not.toContain('#2812');
        expect(joinedStderr).not.toContain('#2813');

        expect(
            findOpenGithubAutoMergePrs({
                runCommand: () =>
                    JSON.stringify([
                        {
                            number: 1,
                            url: 'https://example/1',
                            autoMergeRequest: { enabledAt: 'x' },
                            files: [{ path: '.github/actions/a' }],
                        },
                        { number: 2, url: 'https://example/2', autoMergeRequest: null, files: [{ path: '.github/workflows/ci.yml' }] },
                        { number: 3, url: 'https://example/3', autoMergeRequest: { enabledAt: 'x' }, files: [{ path: 'docs/x.md' }] },
                    ]),
            }),
        ).toEqual([{ number: 1, url: 'https://example/1' }]);

        // Does not dispatch another platform-breakpoint when one is already running on sha.
        let runningBpDispatched = false;
        const runningBpExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=' + sha)) {
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 509,
                            head_branch: 'main',
                            head_sha: sha,
                            status: 'in_progress',
                            conclusion: null,
                            html_url: 'https://example/bp-509',
                        },
                    ],
                });
            }
            if (line.includes('/509/jobs?')) {
                return JSON.stringify({
                    jobs: [{ name: 'Desktop Native (Windows)', status: 'in_progress', conclusion: null }],
                });
            }
            if (line.startsWith('gh workflow run platform-breakpoint.yml')) {
                runningBpDispatched = true;
                return '';
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        ciPolls = 0;
        gatePolls = 0;
        const runningBpResult = await buildNext({
            execute: runningBpExecute,
            date,
            pollIntervalMs: 5_000,
            nowFn: () => now,
            sleepFn: async (ms) => {
                now += ms;
            },
            stderr: { write: () => {} },
        });
        expect(runningBpDispatched).toBe(false);
        expect(runningBpResult.breakpointStatus).toBe('running');
        expect(runningBpResult.breakpointRunId).toBe(509);

        // Does not dispatch another platform-breakpoint when a green run already exists on sha.
        let greenBpDispatched = false;
        const greenBpExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('workflows/platform-breakpoint.yml/runs?head_sha=' + sha)) {
                return JSON.stringify({
                    workflow_runs: [
                        {
                            id: 510,
                            head_branch: 'main',
                            head_sha: sha,
                            status: 'completed',
                            conclusion: 'success',
                            html_url: 'https://example/bp-510',
                        },
                    ],
                });
            }
            if (line.includes('/510/jobs?')) {
                return JSON.stringify({
                    jobs: [{ name: 'breakpoint_ok', status: 'completed', conclusion: 'success' }],
                });
            }
            if (line.includes('/509/jobs?')) {
                return JSON.stringify({
                    jobs: [{ name: 'Desktop Native (Windows)', status: 'in_progress', conclusion: null }],
                });
            }
            if (line.startsWith('gh workflow run platform-breakpoint.yml')) {
                greenBpDispatched = true;
                return '';
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        ciPolls = 0;
        gatePolls = 0;
        const greenBpResult = await buildNext({
            execute: greenBpExecute,
            date,
            pollIntervalMs: 5_000,
            nowFn: () => now,
            sleepFn: async (ms) => {
                now += ms;
            },
            stderr: { write: () => {} },
        });
        expect(greenBpDispatched).toBe(false);
        expect(greenBpResult.breakpointStatus).toBe('green');
        expect(greenBpResult.breakpointRunId).toBe(510);

        // Throws and never prints APP MERGES OK or FREEZE OVER if Reserve EVB Viewer Next tag fails.
        const failedReserveStderr: string[] = [];
        let failedReservePolls = 0;
        const failedReserveExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('/777/jobs?')) {
                failedReservePolls++;
                return JSON.stringify({
                    jobs: [
                        { name: 'Validate release target and credentials', status: 'completed', conclusion: 'success' },
                        {
                            name: 'Reserve EVB Viewer Next tag',
                            status: failedReservePolls >= 2 ? 'completed' : 'in_progress',
                            conclusion: failedReservePolls >= 2 ? 'failure' : null,
                        },
                    ],
                });
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        ciPolls = 0;
        await expect(
            buildNext({
                execute: failedReserveExecute,
                date,
                pollIntervalMs: 5_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                stderr: { write: (chunk) => failedReserveStderr.push(chunk) },
            }),
        ).rejects.toThrow(/tag reservation job concluded 'failure'/u);
        expect(failedReserveStderr.join('')).not.toContain('APP MERGES OK');
        expect(failedReserveStderr.join('')).not.toContain('FREEZE OVER');

        // Phase 2 failure: draft_next fails -> APP MERGES OK printed, throws non-zero, NEVER prints FREEZE OVER.
        const failedDraftStderr: string[] = [];
        let failedDraftPolls = 0;
        const failedDraftExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('/777/jobs?')) {
                failedDraftPolls++;
                return JSON.stringify({
                    jobs: [
                        { name: 'Validate release target and credentials', status: 'completed', conclusion: 'success' },
                        { name: 'Reserve EVB Viewer Next tag', status: 'completed', conclusion: 'success' },
                        ...(failedDraftPolls >= 2
                            ? [{ name: 'Verify and draft EVB Viewer Next', status: 'completed', conclusion: 'failure' }]
                            : [{ name: 'Verify and draft EVB Viewer Next', status: 'in_progress', conclusion: null }]),
                    ],
                });
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        ciPolls = 0;
        await expect(
            buildNext({
                execute: failedDraftExecute,
                date,
                pollIntervalMs: 5_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                stderr: { write: (chunk) => failedDraftStderr.push(chunk) },
            }),
        ).rejects.toThrow(/draft job \(Verify and draft EVB Viewer Next\) concluded 'failure'/u);
        expect(failedDraftStderr.join('')).toContain('APP MERGES OK:');
        expect(failedDraftStderr.join('')).not.toContain('FREEZE OVER');

        // Early packaging-leg failure fails fast without printing FREEZE OVER.
        const failedPkgStderr: string[] = [];
        let failedPkgPolls = 0;
        const failedPkgExecute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.includes('/777/jobs?')) {
                failedPkgPolls++;
                return JSON.stringify({
                    jobs: [
                        { name: 'Validate release target and credentials', status: 'completed', conclusion: 'success' },
                        { name: 'Reserve EVB Viewer Next tag', status: 'completed', conclusion: 'success' },
                        ...(failedPkgPolls >= 2
                            ? [{ name: 'EVB Viewer Next package (windows-2022, x64)', status: 'completed', conclusion: 'failure' }]
                            : [{ name: 'EVB Viewer Next package (windows-2022, x64)', status: 'in_progress', conclusion: null }]),
                    ],
                });
            }
            return execute(command, args);
        };
        dispatchedArgs = null;
        ciPolls = 0;
        await expect(
            buildNext({
                execute: failedPkgExecute,
                date,
                pollIntervalMs: 5_000,
                nowFn: () => now,
                sleepFn: async (ms) => {
                    now += ms;
                },
                stderr: { write: (chunk) => failedPkgStderr.push(chunk) },
            }),
        ).rejects.toThrow(/EVB Viewer Next package \(windows-2022, x64\).*concluded 'failure'/u);
        expect(failedPkgStderr.join('')).toContain('APP MERGES OK:');
        expect(failedPkgStderr.join('')).not.toContain('FREEZE OVER');
    });

    it('blocks .github/ PR merges while any live Stable, Nightly, or Next release.yml run is active and ignores drills', () => {
        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 10,
                        displayTitle: 'Next v0.1.637-nightly.20261221.5',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'completed',
                        conclusion: 'success',
                        url: 'https://example/10',
                    },
                    {
                        databaseId: 11,
                        displayTitle: 'Next drill 0.1.637',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'in_progress',
                        conclusion: null,
                        url: 'https://example/11',
                    },
                    {
                        databaseId: 12,
                        displayTitle: 'Nightly drill v0.1.637-nightly.20261221.1',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'queued',
                        conclusion: null,
                        url: 'https://example/12',
                    },
                ],
            }),
        ).not.toThrow();

        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 13,
                        displayTitle: 'Next v0.1.637-nightly.20261221.6',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'in_progress',
                        conclusion: null,
                        url: 'https://example/13',
                    },
                ],
            }),
        ).toThrow(/Active live release in flight.*Next v0\.1\.637-nightly\.20261221\.6.*\.github\/ changes stay frozen/u);

        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 14,
                        displayTitle: 'Release v0.1.637',
                        event: 'push',
                        headBranch: 'v0.1.637',
                        status: 'in_progress',
                        conclusion: null,
                        url: 'https://example/14',
                    },
                ],
            }),
        ).toThrow(/Active live release in flight.*Release v0\.1\.637/u);

        expect(() =>
            assertNoLiveReleaseInFlight({
                listWorkflowRunsFn: () => [
                    {
                        databaseId: 15,
                        displayTitle: 'Nightly v0.1.637-nightly.20261221.1',
                        event: 'workflow_dispatch',
                        headBranch: 'main',
                        status: 'queued',
                        conclusion: null,
                        url: 'https://example/15',
                    },
                ],
            }),
        ).toThrow(/Active live release in flight.*Nightly v0\.1\.637-nightly\.20261221\.1/u);
    });

    it('refuses to dispatch in buildNext if origin/main moves while waiting for CI', async () => {
        let revParseCalls = 0;
        let dispatched = false;
        const movedSha = 'c'.repeat(40);
        const execute = (command: string, args: string[]) => {
            const line = [command, ...args].join(' ');
            if (line.startsWith('git rev-parse --verify')) {
                return 'b'.repeat(40);
            }
            if (line.startsWith('git rev-parse origin/main')) {
                revParseCalls++;
                return revParseCalls === 1 ? sha : movedSha;
            }
            if (line.startsWith('git diff --numstat')) {
                return '1\t0\tdesktop/src/main.rs';
            }
            if (line.startsWith('git fetch')) {
                return '';
            }
            if (line.startsWith('gh run list --workflow release.yml')) {
                return '[]';
            }
            if (line.includes('workflows/ci.yml/runs?head_sha=' + sha)) {
                return JSON.stringify({
                    workflow_runs: [
                        { id: 85, head_branch: 'main', head_sha: sha, event: 'push', status: 'completed', conclusion: 'success' },
                    ],
                });
            }
            if (line.includes('/85/jobs?')) {
                return 'success';
            }
            if (line.startsWith('gh workflow run')) {
                dispatched = true;
                return '';
            }
            throw new Error('Unexpected command: ' + line);
        };
        await expect(
            buildNext({
                execute,
                date,
                sleepFn: async () => {},
                stderr: { write: () => {} },
            }),
        ).rejects.toThrow(/origin\/main moved/u);
        expect(dispatched).toBe(false);
    });

    it('publishes a verified Next draft locally and treats a second call on an already published version as a no-op', () => {
        const fixture = createPublishFixture({
            // An abandoned higher DRAFT must not block publishing this version.
            releases: [
                { id: 493966976, tag_name: 'next-v0.1.638-nightly.20261223.1', draft: false, prerelease: true },
                { id: 494000001, tag_name: 'next-v0.1.638-nightly.20261223.2', draft: true, prerelease: true },
                { id: 494000002, tag_name: 'next-v0.1.638-nightly.20261223.3', draft: true, prerelease: true },
            ],
        });
        const firstStderr: string[] = [];
        const first = publishNextRelease(fixture.targetVersion, {
            execute: fixture.execute,
            envText: '',
            stderr: { write: (chunk) => firstStderr.push(chunk) },
        });
        expect(first).toEqual({
            tag: fixture.targetTag,
            version: fixture.targetVersion,
            sha: fixture.targetSha,
            releaseId: fixture.releaseId,
            buildRunId: 51257974696,
            files: fixture.files,
            alreadyPublished: false,
            published: true,
        });
        expect(fixture.state()).toEqual({ patchCalls: 1, draftState: false, prereleaseState: true });
        expect(firstStderr.join('')).toContain('Published ' + fixture.targetTag);

        // Second call on the now-published version changes nothing and says so.
        const secondStderr: string[] = [];
        const second = publishNextRelease(fixture.targetVersion, {
            execute: fixture.execute,
            envText: '',
            stderr: { write: (chunk) => secondStderr.push(chunk) },
        });
        expect(second).toEqual({
            tag: fixture.targetTag,
            version: fixture.targetVersion,
            sha: fixture.targetSha,
            releaseId: fixture.releaseId,
            buildRunId: 51257974696,
            files: fixture.files,
            alreadyPublished: true,
            published: false,
        });
        expect(fixture.state().patchCalls).toBe(1);
        expect(secondStderr.join('')).toContain('already published; no changes made');
    });

    it('refuses --publish for every unmet security, CI, breakpoint, inventory, manifest, or digest gate', () => {
        const baseVersion = '0.1.638-nightly.20261223.2';
        const baseTag = 'next-v' + baseVersion;
        const baseFiles = makeManifestFiles(baseVersion);
        const baseManifest = { tag: baseTag, sha, version: baseVersion, releaseId: 494000001, files: baseFiles };

        // Invalid versions (rehearsal, wrong format, prefixed)
        for (const badVersion of ['next-v' + baseVersion, '0.1.638', '0.0.1-nightly.20261223.1', '']) {
            expect(() =>
                publishNextRelease(badVersion, {
                    execute: () => {
                        throw new Error('must not call gh');
                    },
                }),
            ).toThrow(/Invalid Next release version/u);
        }

        const cases: Array<{ name: string; options: IPublishFixtureOptions; envText?: string; error: RegExp }> = [
            {
                name: 'withdrawn in environment',
                options: {},
                envText: `next-v0.1.638-nightly.20261223.1, ${baseTag}`,
                error: /withdrawn/u,
            },
            {
                name: 'withdrawn in repository variable',
                options: { withdrawnVar: baseTag },
                error: /withdrawn/u,
            },
            {
                name: 'missing tag on GitHub',
                options: { tagRef: 'missing' },
                error: /404|Not Found/u,
            },
            {
                name: 'tag does not point directly to a commit',
                options: { tagRef: { ref: 'refs/tags/' + baseTag, object: { type: 'tag', sha } } },
                error: /does not point directly to a commit/u,
            },
            {
                name: 'no release exists for tag',
                options: { releases: [{ id: 493966976, tag_name: 'next-v0.1.638-nightly.20261223.1', draft: false, prerelease: true }] },
                error: /Expected exactly one GitHub release.*found 0/u,
            },
            {
                name: 'duplicate releases exist for tag',
                options: {
                    releases: [
                        { id: 494000001, tag_name: baseTag, draft: true, prerelease: true },
                        { id: 494000002, tag_name: baseTag, draft: true, prerelease: true },
                    ],
                },
                error: /Expected exactly one GitHub release.*found 2/u,
            },
            {
                name: 'release is not a prerelease',
                options: { releases: [{ id: 494000001, tag_name: baseTag, draft: true, prerelease: false }] },
                error: /not a prerelease/u,
            },
            {
                name: 'build run not from release.yml',
                options: {
                    buildRuns: [
                        {
                            id: 1,
                            path: '.github/workflows/ci.yml',
                            event: 'workflow_dispatch',
                            head_branch: 'main',
                            head_sha: sha,
                            display_title: 'Next v' + baseVersion,
                            status: 'completed',
                            conclusion: 'success',
                        },
                    ],
                },
                error: /No release\.yml workflow_dispatch run on main/u,
            },
            {
                name: 'build run not workflow_dispatch',
                options: {
                    buildRuns: [
                        {
                            id: 1,
                            path: '.github/workflows/release.yml',
                            event: 'push',
                            head_branch: 'main',
                            head_sha: sha,
                            display_title: 'Next v' + baseVersion,
                            status: 'completed',
                            conclusion: 'success',
                        },
                    ],
                },
                error: /No release\.yml workflow_dispatch run on main/u,
            },
            {
                name: 'build run not on main',
                options: {
                    buildRuns: [
                        {
                            id: 1,
                            path: '.github/workflows/release.yml',
                            event: 'workflow_dispatch',
                            head_branch: 't3/feature',
                            head_sha: sha,
                            display_title: 'Next v' + baseVersion,
                            status: 'completed',
                            conclusion: 'success',
                        },
                    ],
                },
                error: /No release\.yml workflow_dispatch run on main/u,
            },
            {
                name: 'build run head_sha differs from tag sha',
                options: {
                    buildRuns: [
                        {
                            id: 1,
                            path: '.github/workflows/release.yml',
                            event: 'workflow_dispatch',
                            head_branch: 'main',
                            head_sha: 'b'.repeat(40),
                            display_title: 'Next v' + baseVersion,
                            status: 'completed',
                            conclusion: 'success',
                        },
                    ],
                },
                error: /No release\.yml workflow_dispatch run on main/u,
            },
            {
                name: 'build run did not conclude success',
                options: {
                    buildRuns: [
                        {
                            id: 1,
                            path: '.github/workflows/release.yml',
                            event: 'workflow_dispatch',
                            head_branch: 'main',
                            head_sha: sha,
                            display_title: 'Next v' + baseVersion,
                            status: 'completed',
                            conclusion: 'failure',
                        },
                    ],
                },
                error: /did not succeed/u,
            },
            {
                name: 'build artifact missing or expired',
                options: { artifacts: [{ id: 9001, name: 'next-release-' + baseVersion, expired: true }] },
                error: /Expected one non-expired next-release-/u,
            },
            {
                name: 'build artifact contains unexpected extra file',
                options: { extraArtifactFile: 'unexpected.txt' },
                error: /Unexpected contents in artifact/u,
            },
            {
                name: 'build artifact JSON is malformed',
                options: { manifestRawOverride: '{not-json' },
                error: /Malformed JSON/u,
            },
            {
                name: 'build artifact manifest has extra keys',
                options: { manifestOverride: { ...baseManifest, extra: true } },
                error: /Unexpected keys in Next release manifest/u,
            },
            {
                name: 'build artifact manifest sha differs from tag sha',
                options: { manifestOverride: { ...baseManifest, sha: 'c'.repeat(40) } },
                error: /Manifest from run .* does not match/u,
            },
            {
                name: 'build artifact manifest releaseId differs from GitHub draft',
                options: { manifestOverride: { ...baseManifest, releaseId: 999999 } },
                error: /Manifest from run .* does not match/u,
            },
            {
                name: 'build artifact asset names do not match nativeInstallerNames',
                options: {
                    manifestOverride: {
                        ...baseManifest,
                        files: [{ ...baseFiles[0]!, name: 'EVB-Viewer-Next-wrong.dmg' }, ...baseFiles.slice(1)],
                    },
                },
                error: /nativeInstallerNames/u,
            },
            {
                name: 'live release run active',
                options: {
                    activeLiveRuns: [
                        {
                            databaseId: 888,
                            displayTitle: 'Next v0.1.638-nightly.20261223.3',
                            event: 'workflow_dispatch',
                            headBranch: 'main',
                            status: 'in_progress',
                            conclusion: null,
                            url: 'https://example/888',
                        },
                    ],
                },
                error: /Active live release in flight/u,
            },
            {
                name: 'not higher than an already published Next version',
                options: {
                    releases: [
                        { id: 493966976, tag_name: 'next-v0.1.638-nightly.20261223.3', draft: false, prerelease: true },
                        { id: 494000001, tag_name: baseTag, draft: true, prerelease: true },
                    ],
                },
                error: /must be higher than already published/u,
            },
            {
                name: 'push CI not green',
                options: { ciGatesOk: 'failure' },
                error: /gates_ok/u,
            },
            {
                name: 'breakpoint run missing',
                options: { breakpointRuns: [] },
                error: /No green platform-breakpoint\.yml breakpoint_ok run/u,
            },
            {
                name: 'breakpoint run still in progress',
                options: {
                    breakpointRuns: [
                        {
                            id: 505,
                            head_branch: 'main',
                            head_sha: sha,
                            status: 'in_progress',
                            conclusion: null,
                            html_url: 'https://example/bp-505',
                        },
                    ],
                },
                error: /No green platform-breakpoint\.yml breakpoint_ok run/u,
            },
            {
                name: 'breakpoint_ok job did not succeed',
                options: { breakpointJobs: [{ name: 'breakpoint_ok', status: 'completed', conclusion: 'failure' }] },
                error: /No green platform-breakpoint\.yml breakpoint_ok run/u,
            },
            {
                name: 'remote draft asset size differs from build manifest',
                options: { remoteReleaseFault: 'size' },
                error: /Unexpected Next release or asset digest/u,
            },
            {
                name: 'remote draft asset digest differs from build manifest',
                options: { remoteReleaseFault: 'digest' },
                error: /Unexpected Next release or asset digest/u,
            },
            {
                name: 'remote draft missing an asset',
                options: { remoteReleaseFault: 'missing' },
                error: /Unexpected Next release or asset digest/u,
            },
            {
                name: 'remote draft asset not uploaded',
                options: { remoteReleaseFault: 'state' },
                error: /Unexpected Next release or asset digest/u,
            },
            {
                name: 'tag moved before PATCH',
                options: { remoteReleaseFault: 'tag-moved' },
                error: /Next tag moved/u,
            },
        ];

        for (const testCase of cases) {
            const fixture = createPublishFixture(testCase.options);
            expect(
                () =>
                    publishNextRelease(fixture.targetVersion, {
                        execute: fixture.execute,
                        envText: testCase.envText ?? '',
                        stderr: { write: () => {} },
                    }),
                testCase.name,
            ).toThrow(testCase.error);
            expect(fixture.state().patchCalls, testCase.name + ' must not PATCH').toBe(0);
        }

        // Post-PATCH verification fails if GitHub still reports draft=true or prerelease=false.
        for (const postFault of ['draft-after-patch', 'prerelease-after-patch'] as const) {
            const fixture = createPublishFixture({ remoteReleaseFault: postFault });
            expect(
                () =>
                    publishNextRelease(fixture.targetVersion, {
                        execute: fixture.execute,
                        envText: '',
                        stderr: { write: () => {} },
                    }),
                postFault,
            ).toThrow(/Unexpected Next release or asset digest/u);
            expect(fixture.state().patchCalls).toBe(1);
        }
    });

    it('enforces shipped 0.2.0 feed, artifact and release-record size limits in native staging', async ({ onTestFinished }) => {
        const { artifactBytes, feedBytes, releaseRecordBytes } = shippedUpdaterLimits;
        const root = mkdtempSync(join(tmpdir(), 'native-limits-'));
        onTestFinished(() => rmSync(root, { force: true, recursive: true }));
        const input = join(root, 'input');
        mkdirSync(input);
        const target = nativeMatrix['win-x64'];
        const { primary, other } = nativeInstallerNames(target, version, 'nightly');
        const feedName = other[0]!;
        const installerData = Buffer.from('installer-bytes');
        const sha512 = createHash('sha512').update(installerData).digest('base64');
        const baseFeed = stringify({
            version,
            path: primary,
            sha512,
            files: [{ url: primary, sha512, size: installerData.length }],
            releaseDate: date.toISOString(),
        });
        writeFileSync(join(input, primary), installerData);

        const padFeed = (targetBytes: number) => baseFeed + '\n'.repeat(targetBytes - Buffer.byteLength(baseFeed, 'utf8'));
        writeFileSync(join(input, feedName), padFeed(feedBytes));
        await stageNativeLeg(target, { version, identity: 'nightly', commit: sha }, input, join(root, 'ok-feed'));
        await verifyNativeFeed(target, version, join(root, 'ok-feed'), 'nightly');

        writeFileSync(join(input, feedName), padFeed(feedBytes + 1));
        await expect(stageNativeLeg(target, { version, identity: 'nightly', commit: sha }, input, join(root, 'big-feed'))).rejects.toThrow(
            String(feedBytes),
        );
        await expect(verifyNativeFeed(target, version, input, 'nightly')).rejects.toThrow(String(feedBytes));

        if (process.platform !== 'win32') {
            writeFileSync(join(input, feedName), baseFeed);
            truncateSync(join(input, primary), artifactBytes + 1);
            await expect(
                stageNativeLeg(target, { version, identity: 'nightly', commit: sha }, input, join(root, 'big-bin')),
            ).rejects.toThrow(String(artifactBytes));
            await expect(verifyNativeFeed(target, version, input, 'nightly')).rejects.toThrow(String(artifactBytes));
        }

        const fixture = createPublishFixture({ platforms: 'mac' });
        const withSizedRecord = (targetBytes: number) => (command: string, args: string[]) => {
            const raw = fixture.execute(command, args);
            if (!args.includes('PATCH') && args.includes('repos/{owner}/{repo}/releases/' + fixture.releaseId)) {
                const parsed = v.parse(v.looseObject({}), JSON.parse(raw));
                const base = JSON.stringify({ ...parsed, body: '' });
                const padded = JSON.stringify({ ...parsed, body: 'n'.repeat(targetBytes - Buffer.byteLength(base, 'utf8')) });
                expect(Buffer.byteLength(padded, 'utf8')).toBe(targetBytes);
                return padded;
            }
            return raw;
        };
        expect(() =>
            publishNextRelease(fixture.targetVersion, {
                product: 'native',
                execute: withSizedRecord(releaseRecordBytes + 1),
                stderr: { write: () => {} },
            }),
        ).toThrow(String(releaseRecordBytes));
        expect(fixture.state().patchCalls).toBe(0);
        expect(
            publishNextRelease(fixture.targetVersion, {
                product: 'native',
                execute: withSizedRecord(releaseRecordBytes),
                stderr: { write: () => {} },
            }).published,
        ).toBe(true);
    });
});
