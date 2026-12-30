import assert from 'node:assert/strict';
import { lstat, mkdir, readFile, writeFile } from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { compareSemverTags, isNightlyVersion, isReleaseTagForChannel } from '../../../../packages/contracts/releaseChannels.mjs';
import { assertDesktopAssetSize, nativeMarker, nativeMarkerFile } from '../../desktopReleaseFiles.mjs';
import { nativeInstallerNames, nativeMatrix } from '../../nativeArtifacts';
import { fingerprint } from '../installedProfile';

export const dialogRestart = 'Install and Restart';
const text = { type: 'string' } as const;
const field = v.pipe(v.string(), v.nonEmpty());
const version = v.pipe(
    field,
    v.check((value) => isReleaseTagForChannel('v' + value, 'stable')),
);
const options = v.object({
    system: v.picklist(['mac-arm64', 'win-x64', 'win-arm64', 'linux-x64', 'linux-arm64']),
    commit: v.pipe(v.string(), v.regex(/^[0-9a-f]{40}$/u)),
    version,
    'public-version': version,
    'nightly-version': v.optional(
        v.pipe(
            field,
            v.check((value) => isNightlyVersion(value)),
        ),
    ),
    outgoing: v.optional(field),
    incoming: field,
    public: field,
    nightly: v.optional(field),
    receipt: field,
    live: v.optional(v.boolean(), false),
});

async function asset(path: string) {
    const file = await lstat(path);
    assert.ok(file.isFile(), 'Expected a regular installer');
    const name = basename(path);
    assertDesktopAssetSize(name, file.size);
    return { name, sha256: await fingerprint(path) };
}

export async function plan(args: string[]) {
    const { values } = parseArgs({
        args,
        options: {
            system: text,
            commit: text,
            version: text,
            'public-version': text,
            'nightly-version': text,
            outgoing: text,
            incoming: text,
            public: text,
            nightly: text,
            receipt: text,
            live: { type: 'boolean' },
        },
    });
    const input = v.parse(options, values);
    const { system, commit, live } = input;
    const target = nativeMatrix[system];
    const current = input['public-version'];
    const nightly = input['nightly-version'];
    assert.equal(basename(input.receipt), system + '.json');
    assert.equal(Boolean(input.outgoing), !live);
    assert.equal(Boolean(nightly), Boolean(input.nightly));
    assert.ok(!nightly || (!live && system === 'mac-arm64' && compareSemverTags('v' + nightly, 'v' + current) > 0));
    assert.ok(compareSemverTags('v' + input.version, 'v' + current) > 0 && compareSemverTags('v' + current, 'v0.1.999') > 0);
    async function admit(path: string, release: string, paired = false) {
        const file = resolve(path);
        const { primary, other } = nativeInstallerNames(target, release, isNightlyVersion(release) ? 'native-nightly' : 'stable');
        assert.equal(basename(file), primary);
        if (paired) {
            assert.equal(await readFile(join(dirname(file), nativeMarkerFile), 'utf8'), nativeMarker(release, commit));
        }
        const installer = await asset(file);
        const zip = target.platform === 'darwin' ? await asset(join(dirname(file), v.parse(field, other[0]))) : undefined;
        return { file, version: release, proof: zip ? { ...installer, zip } : installer, payload: zip ?? installer };
    }
    const outgoing = input.outgoing && !live ? await admit(input.outgoing, '0.1.999', true) : undefined;
    const published = await admit(input.public, current);
    const incoming = await admit(input.incoming, input.version, true);
    const preview = input.nightly && nightly ? await admit(input.nightly, nightly) : undefined;
    const transitions = outgoing
        ? [
              { name: 'outgoing-to-public', from: outgoing, to: published, automatic: true, nightly: false },
              { name: 'public-to-incoming-replacement', from: published, to: incoming, automatic: false, nightly: false },
              ...(preview
                  ? [
                        { name: 'outgoing-to-nightly', from: outgoing, to: preview, automatic: true, nightly: true },
                        { name: 'nightly-to-incoming-replacement', from: preview, to: incoming, automatic: false, nightly: true },
                        { name: 'public-to-nightly', from: published, to: preview, automatic: true, nightly: true },
                    ]
                  : []),
          ]
        : [{ name: 'public-to-incoming', from: published, to: incoming, automatic: true, nightly: false }];
    // The paired 0.1.999 is built from the candidate. Only older public readers still show an offer dialog.
    const routes = transitions.map((route) => {
        if (!route.automatic) {
            return { ...route, restartButton: undefined };
        }
        const dialog = route.from === published && compareSemverTags('v' + current, 'v0.2.4') <= 0;
        const restartButton = dialog ? dialogRestart : `Version ${route.to.version} is ready. Click to install and restart.`;
        return { ...route, restartButton };
    });
    const receipt = {
        schemaVersion: 1,
        commit,
        system,
        ...(target.platform === 'win32' ? { installScope: 'current user', notCovered: ['all users, with elevation'] } : {}),
        outgoing: outgoing?.proof,
        public: published.proof,
        incoming: incoming.proof,
        nightly: preview?.proof,
        routes: routes.map((route) => route.name),
    };
    return { target, routes, receipt, destination: resolve(input.receipt) };
}
export type TRoute = Awaited<ReturnType<typeof plan>>['routes'][number];
export type TPackage = TRoute['from'];

// Publish only after every planned transition completed and the same inputs are still present.
export async function finish(args: string[], original: Awaited<ReturnType<typeof plan>>, completed: string[]) {
    const { receipt, destination } = await plan(args);
    assert.equal(destination, original.destination);
    assert.deepEqual(receipt, original.receipt, 'Package inputs changed during the run');
    assert.deepEqual(completed, receipt.routes, 'Incomplete installed update checks');
    await mkdir(dirname(destination), { recursive: true });
    await writeFile(destination, JSON.stringify({ ...receipt, result: 'passed' }) + '\n', { flag: 'wx' });
}

// A receipt left by another launch, or just a file of the right name, is insufficient.
export async function verifiedStage(directory: string, target: TPackage, windows: boolean) {
    const { name, sha256 } = target.payload;
    const path = join(directory, windows ? sha256.slice(0, 16) + '-EVB-setup.exe' : name);
    const stage = v.parse(
        v.object({
            schema: v.literal(1),
            tag: v.literal('v' + target.version),
            artifact: v.literal(name),
            sha256: v.literal(sha256),
            size: v.number(),
        }),
        JSON.parse(await readFile(join(directory, 'stage.json'), 'utf8')),
    );
    assert.equal((await lstat(path)).size, stage.size);
    assert.equal((await asset(path)).sha256, sha256);
}
