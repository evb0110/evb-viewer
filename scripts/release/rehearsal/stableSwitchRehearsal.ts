/**
 * What an installed Electron version does with the native Stable, its withdrawal and the way back, on the
 * private feed with the website's own release choice. Nothing is installed; see frozenClient.ts.
 *
 *   node --import tsx scripts/release/rehearsal/stableSwitchRehearsal.ts <new-dir> [--from v0.1.637]
 */
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { freezeClient, startFrozenClient, type IFrozenClientOptions } from './frozenClient';
import { startPrivateUpdateFeed, syntheticDesktopRelease, type IPrivateFeedPolicy } from './privateUpdateFeed';

const { positionals, values } = parseArgs({ allowPositionals: true, options: { from: { type: 'string', default: 'v0.1.637' } } });
const [target] = positionals;
if (!target) {
    throw new Error('Usage: stableSwitchRehearsal.ts <new-dir> [--from v0.1.637]');
}
const workDir = resolve(target);
mkdirSync(workDir);

const old = values.from;
const native = 'v0.2.0';
const repair = 'v0.2.1';
const laterNightly = 'v0.2.1-nightly.20261227.1';
const feed = await startPrivateUpdateFeed({
    workDir: join(workDir, 'feed'),
    releases: [
        syntheticDesktopRelease(old, { publishedAt: '2026-12-21T00:00:00Z' }),
        syntheticDesktopRelease('v0.1.638-nightly.20261225.1', { publishedAt: '2026-12-25T00:00:00Z' }),
        syntheticDesktopRelease(native, { native: true, publishedAt: '2026-12-26T00:00:00Z' }),
        syntheticDesktopRelease(laterNightly, { publishedAt: '2026-12-27T00:00:00Z' }),
        // The way back: the same Electron app under a number above the native one.
        syntheticDesktopRelease(repair, { publishedAt: '2026-12-28T00:00:00Z' }),
    ],
});

const calm = { stableTags: [old], canaryTag: null, canaryPercent: 0, withdrawnTags: [], activeNightlyTag: null } as const;
const offerNative = { ...calm, stableTags: [native] } as const;
const withdrawn = { ...calm, withdrawnTags: [native] } as const;
const results: string[] = [];
const bundle = await freezeClient(old, feed.httpOrigin, workDir);

const computers = [
    { name: 'Windows x64', platform: 'win32', arch: 'x64', file: 'x64-setup.exe' },
    { name: 'Windows ARM64', platform: 'win32', arch: 'arm64', file: 'arm64-setup.exe' },
    { name: 'macOS', platform: 'darwin', arch: 'arm64', file: 'arm64.zip' },
] as const satisfies readonly (Pick<IFrozenClientOptions, 'platform' | 'arch'> & { name: string; file: string })[];
type TComputer = (typeof computers)[number];
type TClient = ReturnType<typeof startFrozenClient>;

const policy = (next: Partial<IPrivateFeedPolicy>) => feed.setPolicy(next);
const packageOf = (tag: string, { file }: TComputer) => {
    const asset = feed.asset(tag, `EVB-Viewer-${tag.slice(1)}-${file}`);
    assert.ok(asset);
    return asset.sha256;
};

async function scenario(
    name: string,
    computer: Pick<IFrozenClientOptions, 'platform' | 'arch'> & { name: string },
    start: Partial<IPrivateFeedPolicy>,
    steps: (client: TClient) => Promise<void>,
    installed: Partial<IFrozenClientOptions> = {},
) {
    feed.clearFaults();
    policy({ ...calm, ...start });
    const client = startFrozenClient(bundle, workDir, {
        platform: computer.platform,
        arch: computer.arch,
        version: old.slice(1),
        ...installed,
    });
    try {
        await steps(client);
        results.push(`ok    ${computer.name}: ${name}`);
    } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        results.push(`FAIL  ${computer.name}: ${name}\n${message}\n${client.log()}`);
        process.exitCode = 1;
    } finally {
        await client.stop();
    }
}

async function take(client: TClient, tag: string, computer: TComputer) {
    const version = tag.slice(1);
    assert.deepEqual(pick(await client.check()), ['available', version]);
    assert.deepEqual(pick(await client.download()), ['downloaded', version]);
    const done = await client.install();
    assert.equal(done.started, true);
    assert.equal(done.installed, packageOf(tag, computer), 'the installer is not the published package');
}
const pick = ({ phase, version }: { phase: string; version: string | null }) => [phase, version];
async function refusesInstall(client: TClient) {
    const answer = await client.install();
    assert.equal(answer.started, false);
    assert.equal(answer.installed, null);
}

try {
    for (const computer of computers) {
        await scenario(`stays on ${old} while only that is offered`, computer, calm, async (client) => {
            assert.equal((await client.check()).phase, 'no-update');
        });
        await scenario(`takes ${native}`, computer, offerNative, (client) => take(client, native, computer));
        await scenario(`takes ${native} from the mirror when GitHub is away`, computer, offerNative, async (client) => {
            const files = ['latest-win-x64.yml', 'latest-win-arm64.yml', 'latest-mac.yml'];
            files.forEach((name) => feed.setFault({ source: 'github', tag: native, name, fault: 'unavailable' }));
            await take(client, native, computer);
        });
        await scenario('gets it only in its share of the users', computer, { canaryTag: native, canaryPercent: 0 }, async (client) => {
            assert.equal((await client.check()).phase, 'no-update');
            policy({ canaryPercent: 100 });
            assert.deepEqual(pick(await client.check()), ['available', '0.2.0']);
        });
        await scenario(`refuses changed bytes of ${native}`, computer, offerNative, async (client) => {
            const name = `EVB-Viewer-0.2.0-${computer.file}`;
            feed.setFault({ source: 'github', tag: native, name, fault: 'corrupt' });
            assert.equal((await client.check()).phase, 'available');
            assert.equal((await client.download()).phase, 'error');
            await refusesInstall(client);
        });

        // The withdrawal of docs/release-channels.md: exclude the tag, keep the old one eligible.
        await scenario('withdrawn before the check: nothing is offered', computer, withdrawn, async (client) => {
            assert.equal((await client.check()).phase, 'no-update');
        });
        await scenario('withdrawn after the offer: a download is not installed', computer, offerNative, async (client) => {
            assert.equal((await client.check()).phase, 'available');
            policy(withdrawn);
            await client.download();
            await refusesInstall(client);
        });
        await scenario('withdrawn after the download: the copy is dropped at the click', computer, offerNative, async (client) => {
            await client.check();
            assert.equal((await client.download()).phase, 'downloaded');
            policy(withdrawn);
            await refusesInstall(client);
            assert.equal((await client.check()).phase, 'no-update');
        });
        await scenario('the limit: it installs its copy when the website offers nothing at all', computer, offerNative, async (client) => {
            await client.check();
            await client.download();
            policy({ stableTags: [], withdrawnTags: [old, native, repair] });
            assert.equal((await client.install()).installed, packageOf(native, computer));
        });
        await scenario(`after the withdrawal it takes ${repair}`, computer, withdrawn, async (client) => {
            assert.equal((await client.check()).phase, 'no-update');
            policy({ stableTags: [repair] });
            await take(client, repair, computer);
        });
        await scenario(
            `an updater on 0.2.0 never goes down to ${old}, and takes ${repair}`,
            computer,
            withdrawn,
            async (client) => {
                assert.equal((await client.check()).phase, 'no-update');
                policy({ stableTags: [repair] });
                await take(client, repair, computer);
            },
            { version: '0.2.0' },
        );
        await scenario(
            'a Nightly 0.1.638 takes 0.2.0, then the Nightlies of 0.2.1',
            computer,
            { ...offerNative, activeNightlyTag: 'v0.1.638-nightly.20261225.1' },
            async (client) => {
                assert.deepEqual(pick(await client.check()), ['available', '0.2.0']);
                policy({ activeNightlyTag: laterNightly });
                assert.deepEqual(pick(await client.check()), ['available', laterNightly.slice(1)]);
            },
            { version: '0.1.638-nightly.20261225.1' },
        );
    }
    const windows = computers[0];
    await scenario(
        'Windows 10 before version 1803 is not offered the native app',
        windows,
        offerNative,
        async (client) => {
            const answer = await client.check();
            assert.equal(answer.phase, 'no-update');
        },
        { osRelease: '10.0.17133' },
    );
    await scenario(
        `has no updater: the website lists the deb of ${native}`,
        { name: 'Linux', platform: 'linux', arch: 'x64' },
        offerNative,
        async (client) => {
            const answer = await client.check();
            assert.equal(answer.phase, 'unsupported');
            await refusesInstall(client);
            const website = await (await fetch(feed.predecessorEndpoints.landingLatest)).text();
            for (const arch of ['amd64', 'arm64']) {
                assert.ok(website.includes(`EVB-Viewer-0.2.0-${arch}.deb`), arch);
            }
        },
    );
} finally {
    await feed.close();
}
const report = `${results.join('\n')}\n`;
writeFileSync(join(workDir, 'report.txt'), report);
process.stdout.write(report);
