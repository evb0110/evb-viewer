import { spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { parse as parseYaml } from 'yaml';
import { describe, expect, it } from 'vitest';
import { cast } from '@tests/helpers/cast';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

interface IStep {
    id?: string;
    name?: string;
    if?: string;
    run?: string;
    env?: Record<string, string>;
}
const workflow = cast<{ jobs: { finalize: { steps: IStep[] } } }>(parseYaml(readFileSync('.github/workflows/release.yml', 'utf8')));
const { steps } = workflow.jobs.finalize;
const position = (name: string) => {
    const index = steps.findIndex((step) => step.name === name);
    expect(index, name).toBeGreaterThan(-1);
    return index;
};
const lastCheck = 'Check the complete release before users can get it';
const publicCheck = 'Check what installed apps get now';
const promote = 'Promote real release draft';

/** Runs a step in a checkout with the given scripts, and records what it starts. */
async function runStep(name: string, env: Record<string, string>, scripts: string[], failing = '') {
    const root = await createTestTemporaryDirectory('evb-publication-');
    for (const directory of ['scripts/release', 'artifacts']) {
        mkdirSync(join(root, directory), { recursive: true });
    }
    writeFileSync(join(root, 'artifacts', 'app.exe'), 'app');
    for (const script of scripts) {
        writeFileSync(join(root, 'scripts/release', script), "'--verify-only'");
    }
    // Functions, not files on PATH: nothing a shell loads can put the real tools in front of them.
    const stubs = ['node', 'gh']
        .map((tool) => `${tool}() { echo "${tool} $*" >> calls; case "$*" in ${failing || 'nothing'}) return 1;; esac; }\n`)
        .join('');
    writeFileSync(join(root, 'calls'), '');
    const { status, stdout, stderr } = spawnSync('bash', ['--norc', '-c', `${stubs}${steps[position(name)]?.run ?? 'exit 99'}`], {
        cwd: root,
        encoding: 'utf8',
        env: { PATH: '/usr/bin:/bin', TAG: 'v0.2.0', ...env },
    });
    return { status, output: stdout + stderr, calls: readFileSync(join(root, 'calls'), 'utf8').trim().split('\n').filter(Boolean) };
}

describe.skipIf(process.platform === 'win32')('a release reaches users last', () => {
    const current = ['ensure-github-release-assets.mjs', 'verify-update-delivery.mjs'];

    it('checks the draft and the mirror copy right before the promotion, whatever was checked earlier', () => {
        expect(position(promote)).toBe(position(lastCheck) + 1);
        for (const earlier of [
            'Validate final updater artifacts',
            'Generate and verify checksums',
            'Upload immutable assets to draft release',
            'Attest final release assets',
            'Wait for mirror staging',
            'Probe staged Android CAS over public HTTP',
        ]) {
            expect(position(earlier), earlier).toBeLessThan(position(lastCheck));
        }
        expect(steps[position(lastCheck)]?.if).toBe(steps[position(promote)]?.if);
        expect(steps[position('Validate final updater artifacts')]?.env?.EVB_RELEASE_DESKTOP).toBe(
            "${{ needs.gate.outputs.public_release != 'true' && needs.gate.outputs.desktop || '' }}",
        );
    });

    it('checks a public Stable even when the mirror could not follow', () => {
        const step = steps[position(publicCheck)];
        expect(position(publicCheck)).toBeGreaterThan(position('Verify public release and updater mirror'));
        expect(step?.if).toContain('!cancelled()');
        expect(step?.if).toContain("steps.promote.outcome == 'success' || needs.gate.outputs.public_release == 'true'");
        expect(step?.if).toContain("needs.gate.outputs.channel == 'stable'");
    });

    it('checks the draft of both channels, and the delivery of a Stable', async () => {
        const stable = await runStep(lastCheck, { EVB_RELEASE_CHANNEL: 'stable' }, current);
        expect(stable.status, stable.output).toBe(0);
        expect(stable.calls).toEqual([
            'node scripts/release/ensure-github-release-assets.mjs v0.2.0 artifacts/app.exe --verify-only',
            'node scripts/release/verify-update-delivery.mjs before v0.2.0 artifacts',
        ]);
        const nightly = await runStep(lastCheck, { EVB_RELEASE_CHANNEL: 'nightly' }, current);
        expect(nightly.calls).toEqual(stable.calls.slice(0, 1));
    });

    it.each(['*--verify-only', '*before*'])('does not go on after a failed check (%s)', async (failing) => {
        expect((await runStep(lastCheck, { EVB_RELEASE_CHANNEL: 'stable' }, current, failing)).status).not.toBe(0);
    });

    it('refuses a Stable candidate without these checks, but still resumes an older Nightly and an older public Stable', async () => {
        const stable = await runStep(lastCheck, { EVB_RELEASE_CHANNEL: 'stable' }, []);
        expect(stable.status).toBe(1);
        expect(stable.output).toContain('Cut the release from a newer commit');
        expect((await runStep(lastCheck, { EVB_RELEASE_CHANNEL: 'nightly' }, [])).status).toBe(0);
        const recovery = await runStep(publicCheck, {}, []);
        expect(recovery.status).toBe(0);
        expect(recovery.calls).toEqual([]);
    });

    it('says what to do when GitHub does not confirm the promotion', async () => {
        const result = await runStep(promote, { EVB_RELEASE_CHANNEL: 'stable' }, current, '*edit*');
        expect(result.status).toBe(1);
        expect(result.output).toContain('tag=v0.2.0');
        expect((await runStep(promote, { EVB_RELEASE_CHANNEL: 'stable' }, current)).calls).toEqual([
            'gh release edit v0.2.0 --draft=false',
        ]);
        expect((await runStep(promote, { EVB_RELEASE_CHANNEL: 'nightly' }, current)).calls).toEqual([
            'gh release edit v0.2.0 --draft=false --prerelease --latest=false',
        ]);
    });
});
