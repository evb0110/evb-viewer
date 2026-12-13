import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cast } from '@tests/helpers/cast';
import { describe, expect, it } from 'vitest';
import { getStaticYAMLValue, parseYAML } from 'yaml-eslint-parser';

interface IJob {
    environment: string;
    if?: string;
    steps: Array<{ id?: string; run?: string; env?: Record<string, string> }>;
}

const workflow = cast<{ jobs: { gate: IJob; package_android: IJob; finalize: IJob } }>(
    getStaticYAMLValue(parseYAML(readFileSync('.github/workflows/release.yml', 'utf8'))),
);
const { gate, package_android: android, finalize } = workflow.jobs;
const selection = gate.steps.find((step) => step.id === 'android');
const packaging = android.steps.find((step) => step.id === 'android_package');
const candidate = {
    GITHUB_EVENT_NAME: 'workflow_dispatch',
    GITHUB_REF: 'refs/heads/main',
    GITHUB_REF_PROTECTED: 'true',
    INPUT_CANDIDATE_SHA: 'a'.repeat(40),
    INPUT_VERSION: '0.1.611',
    TARGET_SHA: 'a'.repeat(40),
    TARGET_VERSION: '0.1.611',
    DRILL: 'false',
    ANDROID_DRILL: 'false',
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
    it('keeps drills explicitly selectable without production credentials', () => {
        expect(select({ ...tag, DRILL: 'true', ANDROID_DRILL: 'true', ANDROID_PUBLIC: '' })).toBe('enabled=true');
        expect(select({ DRILL: 'true' })).toBe('enabled=false');
        expect(select({ ANDROID_DRILL: 'true' })).toContain('only for isolated dry-run');
    });
    it('does not admit signing secrets to gate, finalize, or a drill', () => {
        expect(gate.environment).toBe('release');
        expect(finalize.environment).toBe('release');
        expect(JSON.stringify([gate, finalize])).not.toContain('secrets.ANDROID_');
        expect(android.environment).toBe("${{ needs.gate.outputs.drill == 'false' && 'android-release' || 'release' }}");
        expect(android.if).toContain("needs.gate.outputs.public_release != 'true'");
        expect(android.if).toContain("needs.gate.outputs.android == 'true'");
        for (const name of [
            'ANDROID_KEYSTORE_BASE64',
            'ANDROID_KEYSTORE_PASSWORD',
            'ANDROID_KEY_ALIAS',
            'ANDROID_KEY_PASSWORD',
            'ANDROID_OTA_SIGNING_KEY',
        ]) {
            expect(packaging?.env?.[name]).toBe("${{ needs.gate.outputs.drill == 'false' && secrets." + name + " || '' }}");
            expect(packaging?.run).toContain(name);
        }
        expect(packaging?.run).toContain('Missing Android release configuration');
    });
});
