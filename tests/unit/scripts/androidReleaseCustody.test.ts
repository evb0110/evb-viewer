import { spawnSync } from 'node:child_process';
import { generateKeyPairSync } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ANDROID_SIGNING_CERT_SHA256 } from '@contracts/androidRelease';
import { androidReleaseConfig } from '@scripts/android/releaseConfig';
import { cast } from '@tests/helpers/cast';
import { describe, expect, it } from 'vitest';
import { getStaticYAMLValue, parseYAML } from 'yaml-eslint-parser';

interface IJob {
    environment: string;
    if?: string;
    steps: Array<{ id?: string; if?: string; run?: string; env?: Record<string, string> }>;
}

const workflow = cast<{ env: Record<string, string>; jobs: { gate: IJob; package_android: IJob; finalize: IJob } }>(
    getStaticYAMLValue(parseYAML(readFileSync('.github/workflows/release.yml', 'utf8'))),
);
const { gate, package_android: android, finalize } = workflow.jobs;
const selection = gate.steps.find((step) => step.id === 'android');
const packaging = android.steps.find((step) => step.id === 'android_package');
const candidate = {
    GITHUB_EVENT_NAME: 'workflow_dispatch',
    EVB_RELEASE_CHANNEL: 'stable',
    GITHUB_REF: 'refs/heads/main',
    GITHUB_REF_PROTECTED: 'true',
    INPUT_CANDIDATE_SHA: 'a'.repeat(40),
    INPUT_VERSION: '0.1.611',
    TARGET_SHA: 'a'.repeat(40),
    TARGET_VERSION: '0.1.611',
    DRILL: 'false',
    ANDROID_DRILL: 'false',
    ANDROID_PUBLIC: 'true',
    ANDROID_NIGHTLY: 'true',
    PUBLIC_RELEASE: 'false',
};
const tag = {
    GITHUB_EVENT_NAME: 'push',
    GITHUB_REF: 'refs/tags/v0.1.611',
    INPUT_CANDIDATE_SHA: '',
    INPUT_VERSION: '',
};

// Exercise the actual Actions step with a synthetic, credential-free environment.
function select(overrides: Partial<typeof candidate>) {
    const dir = mkdtempSync(join(tmpdir(), 'android-gate-'));
    const output = join(dir, 'outputs');
    try {
        const result = spawnSync('/bin/bash', ['-c', selection?.run ?? 'exit 99'], {
            encoding: 'utf8',
            env: { ...candidate, ...overrides, GITHUB_OUTPUT: output },
        });
        return result.status === 0 ? readFileSync(output, 'utf8').trim() : result.stdout.trim();
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

describe('Android release custody', () => {
    it('requires a protected, exact main candidate when opted in', () => {
        expect(select({})).toBe('enabled=true');
        for (const invalid of [
            tag,
            { INPUT_CANDIDATE_SHA: '', INPUT_VERSION: '' },
            { GITHUB_REF: 'refs/heads/other' },
            { GITHUB_REF_PROTECTED: 'false' },
            { INPUT_CANDIDATE_SHA: 'b'.repeat(40) },
            { INPUT_VERSION: '0.1.612' },
        ]) {
            expect(select(invalid)).toContain('Dispatch release.yml from protected main with candidate_sha and version');
        }
    });
    it('preserves desktop-only direct tags and already-public recovery', () => {
        expect(select({ ...tag, ANDROID_PUBLIC: '' })).toBe('enabled=false');
        expect(select({ ...tag, ANDROID_PUBLIC: 'false' })).toBe('enabled=false');
        expect(select({ ...tag, PUBLIC_RELEASE: 'true' })).toBe('enabled=false');
        expect(select({ INPUT_CANDIDATE_SHA: '', INPUT_VERSION: '', PUBLIC_RELEASE: 'true' })).toBe('enabled=false');
    });
    it('keeps drills explicitly selectable without production credentials', () => {
        expect(select({ ...tag, DRILL: 'true', ANDROID_DRILL: 'true', ANDROID_PUBLIC: '' })).toBe('enabled=true');
        expect(select({ DRILL: 'true' })).toBe('enabled=false');
        expect(select({ DRILL: 'true', EVB_RELEASE_CHANNEL: 'nightly' })).toBe('enabled=true');
        expect(select({ ANDROID_DRILL: 'true' })).toContain('only for isolated dry-run');
    });
    it('requires both signing custody and explicit Android opt-in before live Nightly', () => {
        const liveNightly = {
            EVB_RELEASE_CHANNEL: 'nightly',
            INPUT_VERSION: '0.1.611-nightly.20261215.1',
            TARGET_VERSION: '0.1.611-nightly.20261215.1',
        };
        expect(select(liveNightly)).toBe('enabled=true');
        expect(select({ ...liveNightly, ANDROID_PUBLIC: '' })).toContain('requires the existing Android signing custody');
        expect(select({ ...liveNightly, ANDROID_NIGHTLY: '' })).toContain('explicit Android Nightly opt-in');
        expect(select({ ...liveNightly, ANDROID_NIGHTLY: 'false' })).toContain('explicit Android Nightly opt-in');
        expect(select({ ...liveNightly, GITHUB_REF: 'refs/heads/other' })).toContain('Dispatch release.yml from protected main');
        expect(select({ ...liveNightly, DRILL: 'true', ANDROID_PUBLIC: '', ANDROID_NIGHTLY: '' })).toBe('enabled=true');
        expect(select({ ANDROID_NIGHTLY: '' })).toBe('enabled=true');
    });
    it('does not admit signing secrets to gate, finalize, or a drill', () => {
        expect(gate.environment).toBe("${{ inputs.channel == 'nightly' && 'nightly' || 'release' }}");
        expect(finalize.environment).toBe("${{ needs.gate.outputs.channel == 'nightly' && 'nightly' || 'release' }}");
        expect(selection?.env?.ANDROID_PUBLIC).toBe('${{ vars.EVB_ANDROID_RELEASE_ENABLED }}');
        expect(selection?.env?.ANDROID_NIGHTLY).toBe('${{ vars.EVB_ANDROID_NIGHTLY_RELEASE_ENABLED }}');
        expect(packaging?.env?.EVB_RELEASE_CHANNEL).toBe('${{ needs.gate.outputs.channel }}');
        expect(android.environment).toBe("${{ needs.gate.outputs.drill == 'false' && 'android-release' || 'android-drill' }}");
        expect(android.if).toContain("needs.gate.outputs.public_release != 'true'");
        expect(android.if).toContain("needs.gate.outputs.android == 'true'");
        const drill = android.steps.find((step) => step.id === 'android_drill');
        expect(packaging?.if).toBe("${{ needs.gate.outputs.drill == 'false' }}");
        expect(packaging?.env?.DRILL).toBe('false');
        expect(drill?.if).toBe("${{ needs.gate.outputs.drill == 'true' }}");
        expect(drill?.env?.DRILL).toBe('true');
        expect(drill?.run).toBe('bash scripts/android/package-release.sh');
        const drillJob = { ...android, steps: android.steps.filter((step) => step.id !== 'android_package') };
        for (const inputs of [
            JSON.stringify([workflow.env, drillJob]),
            readFileSync('.github/actions/setup-android/action.yml', 'utf8'),
            readFileSync('.github/actions/setup-ci-env/action.yml', 'utf8'),
        ]) {
            expect(inputs).not.toMatch(/secrets[.[]|secrets:\s*inherit|ANDROID_KEYSTORE|ANDROID_KEY_PASSWORD|ANDROID_OTA_SIGNING_KEY/u);
        }
        for (const name of [
            'ANDROID_KEYSTORE_BASE64',
            'ANDROID_KEYSTORE_PASSWORD',
            'ANDROID_KEY_ALIAS',
            'ANDROID_KEY_PASSWORD',
            'ANDROID_OTA_SIGNING_KEY',
        ]) {
            expect(JSON.stringify([gate, finalize])).not.toContain(name);
            expect(JSON.stringify(drillJob)).not.toContain(name);
            expect(packaging?.env?.[name]).toBe('${{ secrets.' + name + ' }}');
            expect(packaging?.run).toContain(name);
        }
        for (const field of ['TRUSTED_OTA_KEYS', 'OTA_KEY_ID', 'MIN_SHELL_VERSION_CODE', 'SIGNING_CERT_SHA256']) {
            const name = field === 'SIGNING_CERT_SHA256' ? 'EXPECTED_ANDROID_CERT' : 'EVB_ANDROID_' + field;
            expect(packaging?.env?.[name]).toBe('${{ vars.EVB_ANDROID_' + field + ' }}');
        }
        expect(packaging?.run).toContain('Missing Android release configuration');
        expect(JSON.stringify(android)).not.toContain('NIGHTLY_ANDROID_');
        expect(JSON.stringify(android)).not.toContain('MIRROR_S3_');
        expect(JSON.stringify(finalize)).not.toContain('EVB_ANDROID_NIGHTLY_TRUSTED_OTA_KEYS');
    });
    it('rejects inherited signing inputs before a drill runs any packaging command', () => {
        for (const name of [
            'ANDROID_KEYSTORE_BASE64',
            'ANDROID_KEYSTORE_PASSWORD',
            'ANDROID_KEY_ALIAS',
            'ANDROID_KEY_PASSWORD',
            'ANDROID_OTA_SIGNING_KEY',
            'EVB_ANDROID_OTA_PRIVATE_KEY_FILE',
            'EVB_ANDROID_TRUSTED_OTA_KEYS',
            'EVB_ANDROID_OTA_KEY_ID',
            'EVB_ANDROID_MIN_SHELL_VERSION_CODE',
            'EVB_ANDROID_SIGNING_CERT_SHA256',
            'EXPECTED_ANDROID_CERT',
        ]) {
            const result = spawnSync('/bin/bash', ['scripts/android/package-release.sh'], {
                env: { DRILL: 'true', [name]: 'fixture-must-not-leak' },
                encoding: 'utf8',
            });
            expect(result.status).toBe(1);
            expect(result.stderr.trim()).toBe('Refusing a drill with inherited Android signing configuration.');
            expect(result.stdout).toBe('');
        }
    });
    it('restricts drills to channel-bound synthetic tags and identities', () => {
        for (const channel of ['stable', 'nightly']) {
            const nightly = channel === 'nightly';
            const TAG = nightly ? 'v0.0.0-nightly.drill.1234' : 'v0.0.0-drill.1234';
            const env = { EVB_RELEASE_CHANNEL: channel, DRILL: 'true', TAG };
            expect(androidReleaseConfig(env)).toEqual({
                code: 1,
                certificate: null,
                packageId: 'com.evbviewer.app',
            });
            expect(() => androidReleaseConfig({ ...env, EVB_RELEASE_CHANNEL: nightly ? 'stable' : 'nightly' })).toThrow();
            expect(() => androidReleaseConfig({ ...env, DRILL: 'false' })).toThrow();
        }
    });
    it('uses the existing app package, APK certificate, OTA key and shell floor in both public channels', () => {
        const pin = generateKeyPairSync('ed25519').publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
        const env = {
            EVB_RELEASE_CHANNEL: 'stable',
            DRILL: 'false',
            TAG: 'v0.1.611',
            EXPECTED_ANDROID_CERT: ANDROID_SIGNING_CERT_SHA256 ?? '',
            EVB_ANDROID_MIN_SHELL_VERSION_CODE: '105910',
            EVB_ANDROID_OTA_KEY_ID: 'fixture',
            EVB_ANDROID_TRUSTED_OTA_KEYS: 'fixture:' + pin,
        };
        expect(androidReleaseConfig(env)).toEqual({
            packageId: 'com.evbviewer.app',
            code: 106110,
            certificate: ANDROID_SIGNING_CERT_SHA256,
        });
        const TAG = 'v0.1.611-nightly.20261215.1';
        expect(() => androidReleaseConfig({ ...env, TAG })).toThrow('Invalid Android release tag');
        const nightly = { ...env, TAG, EVB_RELEASE_CHANNEL: 'nightly' };
        expect(androidReleaseConfig(nightly)).toMatchObject({
            packageId: 'com.evbviewer.app',
            certificate: ANDROID_SIGNING_CERT_SHA256,
        });
        expect(() => androidReleaseConfig({ ...nightly, EXPECTED_ANDROID_CERT: 'a'.repeat(64) })).toThrow('certificate pin');
        expect(() => androidReleaseConfig({ ...nightly, EVB_ANDROID_TRUSTED_OTA_KEYS: '' })).toThrow('trusted Android OTA');
        expect(() => androidReleaseConfig({ ...nightly, EVB_ANDROID_OTA_KEY_ID: 'untrusted' })).toThrow('release trust bundle');
        expect(() => androidReleaseConfig({ ...env, EVB_RELEASE_CHANNEL: 'other' })).toThrow();
        expect(() => androidReleaseConfig({ ...env, EVB_ANDROID_MIN_SHELL_VERSION_CODE: '106111' })).toThrow('minimum shell');
        expect(() => androidReleaseConfig({ ...env, DRILL: 'yes' })).toThrow();
    });
});
