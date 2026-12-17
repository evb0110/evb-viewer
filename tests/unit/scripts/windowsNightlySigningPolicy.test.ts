import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';
import { cast } from '@tests/helpers/cast';
import {
    assertEmbeddedWindowsPublisher,
    assertStableReturnFeed,
    assertWindowsPublisher,
    selectStableReturnAssets,
} from '../../../scripts/release/assert-windows-publisher.mjs';

interface IWorkflowStep {
    name: string;
    if?: string;
    run?: string;
}

const workflow = cast<{
    env: Record<string, string>;
    jobs: Record<'gate' | 'package', { steps: IWorkflowStep[] }>;
}>(parseYaml(readFileSync('.github/workflows/release.yml', 'utf8')));
function step(job: 'gate' | 'package', name: string) {
    const found = workflow.jobs[job].steps.find((item) => item.name === name);
    if (!found) {
        throw new Error('Missing workflow step: ' + name);
    }
    return found;
}

const publisher = 'Éditions EVB, Inc.';
const official = 'evb0110/evb-viewer';
const tag = 'v1.2.3';
const installerName = 'EVB-Viewer-1.2.3-x64-setup.exe';
const feedName = 'latest-win-x64.yml';
const sha256 = 'a'.repeat(64);
const sha512 = 'c3ludGhldGlj';
const makeAsset = (name: string) => ({
    name,
    state: 'uploaded',
    size: 128,
    browser_download_url: `https://github.com/${official}/releases/download/${tag}/${name}`,
    digest: `sha256:${sha256}`,
});
const stableRelease = {
    tag_name: tag,
    draft: false,
    prerelease: false,
    assets: [makeAsset(installerName), makeAsset(feedName)],
};

describe('Windows update publisher continuity', () => {
    it('uses the pinned updater’s exact signed CN, not a substring or a merely valid signature', () => {
        const valid = {
            Status: 'Valid',
            Subject: 'CN="Éditions EVB, Inc.", O="Éditions EVB, Inc.", C=US',
        };
        expect(() => assertWindowsPublisher(valid, publisher)).not.toThrow();
        for (const signature of [
            {
                ...valid,
                Status: 'NotSigned',
            },
            {
                ...valid,
                Subject: valid.Subject.replace('CN=', 'OU='),
            },
            {
                ...valid,
                Subject: valid.Subject.replace('CN="Éditions EVB, Inc.', 'CN="Éditions EVB, Inc. impostor'),
            },
            {
                ...valid,
                Subject: valid.Subject.replace('CN="Éditions', 'CN="éditions'),
            },
        ]) {
            expect(() => assertWindowsPublisher(signature, publisher)).toThrow('valid Authenticode');
        }
        expect(() => assertWindowsPublisher(valid, '')).toThrow('common name');
        expect(() => assertWindowsPublisher(valid, 'CN=Éditions EVB')).toThrow('common name');
    });

    it('verifies the application embeds exactly the same expected publisher', () => {
        expect(() => assertEmbeddedWindowsPublisher('provider: github\npublisherName:\n  - Éditions EVB, Inc.\n', publisher)).not.toThrow();
        for (const source of [
            'provider: github\n',
            '- invalid-entry\n',
            'publisherName: ["Other Publisher"]\n',
            'publisherName: ["Éditions EVB, Inc.", "Other Publisher"]\n',
        ]) {
            expect(() => assertEmbeddedWindowsPublisher(source, publisher)).toThrow('embed exactly');
        }
    });

    it('requires a real published Stable installer and exact updater feed for each architecture', () => {
        const selection = selectStableReturnAssets(stableRelease, official, 'x64');
        expect(selection.version).toBe('1.2.3');
        expect(selection.installer).toMatchObject({
            name: installerName,
            sha256,
        });
        expect(selection.feed.name).toBe(feedName);
        expect(() => selectStableReturnAssets(stableRelease, official, 'arm64')).toThrow('arm64');
        expect(() => selectStableReturnAssets(stableRelease, 'someone/fork', 'x64')).toThrow('official GitHub');
        for (const candidate of [
            {
                ...stableRelease,
                draft: true,
            },
            {
                ...stableRelease,
                prerelease: true,
            },
            {
                ...stableRelease,
                tag_name: 'v1.2.3-nightly.20261215.1',
            },
            {
                ...stableRelease,
                assets: [makeAsset(installerName)],
            },
            {
                ...stableRelease,
                assets: [
                    {
                        ...makeAsset(installerName),
                        digest: '',
                    },
                    makeAsset(feedName),
                ],
            },
            {
                ...stableRelease,
                assets: [
                    {
                        ...makeAsset(installerName),
                        browser_download_url: 'https://example.com/test.exe',
                    },
                    makeAsset(feedName),
                ],
            },
        ]) {
            expect(() => selectStableReturnAssets(candidate, official, 'x64')).toThrow();
        }

        const sample = `version: 1.2.3\nfiles:\n  - url: ${installerName}\n    sha512: ${sha512}\n`;
        expect(() => assertStableReturnFeed(sample, selection.version, selection.installer, sha512)).not.toThrow();
        for (const source of [
            sample.replace('1.2.3\n', '1.2.4\n'),
            sample.replace(installerName, 'redirected-installer.exe'),
            sample.replace(sha512, 'different-hash'),
            'version: 1.2.3\nfiles: [invalid-entry]\n',
            'null\n',
        ]) {
            expect(() => assertStableReturnFeed(source, selection.version, selection.installer, sha512)).toThrow('exact Stable installer');
        }
    });

    it('runs the Stable return check only for Nightly and pins all newly packaged enrolled Windows releases', () => {
        const steps = workflow.jobs.package.steps;
        const stableReturn = step('package', 'Verify signed Stable return path for Windows');
        const candidate = step('package', 'Verify Windows update publisher');
        expect(workflow.env.EVB_WINDOWS_UPDATER_PUBLISHER).toBe('${{ vars.EVB_WINDOWS_UPDATER_PUBLISHER }}');
        expect(stableReturn?.if).toBe(
            "runner.os == 'Windows' && needs.gate.outputs.channel == 'nightly' && env.EVB_WINDOWS_UPDATER_PUBLISHER != ''",
        );
        expect(stableReturn?.run).toContain('assert-windows-publisher.mjs stable-return');
        expect(steps.indexOf(stableReturn)).toBeLessThan(steps.findIndex((item) => item.name === 'Configure Windows signing'));
        expect(candidate?.if).toBe("runner.os == 'Windows' && env.EVB_WINDOWS_UPDATER_PUBLISHER != ''");
        expect(candidate?.run).toContain('assert-windows-publisher.mjs candidate');
        expect(steps.indexOf(candidate)).toBeGreaterThan(steps.findIndex((item) => item.name === 'Verify Windows signature'));
    });

    it.skipIf(process.platform === 'win32')(
        'preserves pre-enrollment Stable, but never lets enrolled Stable or Nightly fall back to unsigned Windows',
        () => {
            const gate = step('gate', 'Validate signing credentials').run;
            if (!gate) {
                throw new Error('Missing signing gate script');
            }
            const run = (channel: string, pin: string, signed: boolean, ready = false) =>
                spawnSync('bash', ['-c', gate], {
                    encoding: 'utf8',
                    env: {
                        PATH: process.env.PATH,
                        EVB_RELEASE_CHANNEL: channel,
                        EVB_NIGHTLY_RELEASE_READY: String(ready),
                        EVB_WINDOWS_UPDATER_PUBLISHER: pin,
                        MAC_EXPECT_DEVELOPER_TEAM_ID: 'ABCDEFGHIJ',
                        CSC_LINK: 'fixture',
                        CSC_KEY_PASSWORD: 'fixture',
                        APPLE_API_KEY: 'fixture',
                        APPLE_API_KEY_ID: 'fixture',
                        APPLE_API_ISSUER: 'fixture',
                        SENTRY_AUTH_TOKEN: 'fixture',
                        SENTRY_ORG: 'fixture',
                        SENTRY_DESKTOP_PROJECT: 'fixture',
                        SENTRY_DESKTOP_DSN: 'fixture',
                        WIN_CSC_LINK: signed ? 'fixture' : '',
                        WIN_CSC_KEY_PASSWORD: signed ? 'fixture' : '',
                    },
                });
            expect(run('stable', '', false).status).toBe(0);
            expect(run('stable', '', false, true).status).toBe(0);
            expect(run('nightly', '', false).status).toBe(0);
            expect(run('stable', publisher, false).stdout).toContain('requires Authenticode');
            expect(run('stable', publisher, true).status).toBe(0);
            expect(run('stable', '', true, true).stdout).toContain('repository pin');
            expect(run('nightly', '', true).stdout).toContain('repository pin');
            expect(run('nightly', publisher, false).stdout).toContain('requires Authenticode');
            expect(run('nightly', publisher, true).status).toBe(0);
        },
    );
});
