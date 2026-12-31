import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';
import { cast } from '@tests/helpers/cast';
import { assertWindowsPublisher } from '../../../scripts/release/assert-windows-publisher.mjs';

interface IWorkflowStep {
    name: string;
    if?: string;
    run?: string;
}

const workflow = cast<{
    env: Record<string, string>;
    jobs: Record<'gate', { steps: IWorkflowStep[] }>;
}>(parseYaml(readFileSync('.github/workflows/release.yml', 'utf8')));
function step(job: 'gate', name: string) {
    const found = workflow.jobs[job].steps.find((item) => item.name === name);
    if (!found) {
        throw new Error('Missing workflow step: ' + name);
    }
    return found;
}

const publisher = 'Éditions EVB, Inc.';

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
