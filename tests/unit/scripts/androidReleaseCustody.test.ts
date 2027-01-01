import { spawnSync } from 'node:child_process';
import { generateKeyPairSync } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ANDROID_SIGNING_CERT_SHA256 } from '@contracts/androidRelease';
import { androidReleaseConfig } from '@scripts/android/releaseConfig';
import { cast } from '@tests/helpers/cast';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';

interface IJob {
    environment?: string;
    if?: string;
    steps: Array<{ id?: string; if?: string; run?: string; env?: Record<string, string> }>;
}

const workflow = cast<{ env: Record<string, string>; jobs: { gate: IJob; build_android: IJob; package_android: IJob; finalize: IJob } }>(
    parseYaml(readFileSync('.github/workflows/release.yml', 'utf8')),
);
const { gate, build_android: build, package_android: android, finalize } = workflow.jobs;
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
    ANDROID_PUBLIC: 'true',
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
    it('does not admit signing secrets to gate or finalize', () => {
        expect(gate.environment).toBe("${{ inputs.channel == 'nightly' && 'nightly' || 'release' }}");
        expect(finalize.environment).toBe('release');
        expect(selection?.env?.ANDROID_PUBLIC).toBe('${{ vars.EVB_ANDROID_RELEASE_ENABLED }}');
        expect(packaging?.env?.EVB_RELEASE_CHANNEL).toBe('${{ needs.gate.outputs.channel }}');
        expect(android.environment).toBe('android-release');
        expect(android.if).toContain("needs.gate.outputs.public_release != 'true'");
        expect(android.if).toContain("needs.gate.outputs.android == 'true'");
        expect(build.environment).toBeUndefined();
        const unsigned = { ...android, steps: android.steps.filter((step) => step.id !== 'android_package') };
        for (const inputs of [
            JSON.stringify([workflow.env, build, unsigned]),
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
            expect(JSON.stringify(unsigned)).not.toContain(name);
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
    it('signs only the APK whose digest the build or the attested rehearsal names', () => {
        const source = 'inputs.promote_run && needs.promote_native.outputs.android_';
        expect(build.if).toContain("inputs.promote_run == ''");
        expect(build.if).toContain("needs.gate.outputs.channel == 'stable'");
        expect(android.if).toContain("(inputs.promote_run && needs.promote_native.result || needs.build_android.result) == 'success'");
        expect(JSON.stringify(android.steps)).toContain(source + 'id || needs.build_android.outputs.artifact_id }}');
        expect(packaging?.env?.UNSIGNED_SHA256).toBe('${{ ' + source + 'sha256 || needs.build_android.outputs.sha256 }}');
        const script = readFileSync('scripts/android/package-release.sh', 'utf8');
        expect(script).toContain('echo "$UNSIGNED_SHA256  $unsigned" | sha256sum --check --strict -\napksigner sign ');
        // The signing job has no WASM build to compare with, so the build checks the contents.
        expect(script).not.toMatch(/gradlew|build-android-web|assertAndroidBundle/u);
        expect(JSON.stringify(build.steps)).toContain('assertAndroidBundle.mjs');
    });
    it('uses the existing app package, APK certificate, OTA key and shell floor in both public channels', () => {
        const pin = generateKeyPairSync('ed25519').publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
        const env = {
            EVB_RELEASE_CHANNEL: 'stable',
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
    });
});
