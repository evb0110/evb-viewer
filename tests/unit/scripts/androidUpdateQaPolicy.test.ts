import { readFileSync } from 'node:fs';
import { getStaticYAMLValue, parseYAML } from 'yaml-eslint-parser';
import { describe, expect, it } from 'vitest';
import { cast } from '@tests/helpers/cast';

interface IWorkflowStep {
    name?: string;
    env?: Record<string, string>;
    if?: string;
    run?: string;
    with?: Record<string, unknown>;
}

interface IWorkflowJob {
    if?: string;
    needs: string[];
    env?: Record<string, string>;
    'timeout-minutes': number;
    steps: IWorkflowStep[];
}

const workflow = cast<{ jobs: Record<string, IWorkflowJob> }>(
    getStaticYAMLValue(parseYAML(readFileSync('.github/workflows/ci.yml', 'utf8'))),
);
function job(name: string): IWorkflowJob {
    const entry = workflow.jobs[name];
    if (!entry) {
        throw new Error(`CI job not found: ${name}`);
    }
    return entry;
}
const build = job('android_build');
const step = (name: string) => build.steps.find((entry) => entry.name === name);
const after = (name: string) => build.steps.findIndex((entry) => entry.name === name);
const fixtureStep = 'Build the synthetic .606 channel fixture after the ordinary APKs';
const guard = "${{ env.EVB_ANDROID_CHANNEL_QA == 'true' }}";

describe('hosted Android channel QA policy', () => {
    it('adds the fixture only to an already selected, explicitly marked same-repo land build', () => {
        const eligibility = [
            "github.event_name == 'pull_request'",
            '!github.event.pull_request.draft',
            "github.event.pull_request.base.ref == 'main'",
            'github.event.pull_request.head.repo.id == github.event.repository.id',
            "contains(github.event.pull_request.labels.*.name, 'land')",
            "contains(github.event.pull_request.body, '[android-update-qa]')",
            "(github.event.action != 'labeled' || github.event.label.name == 'land')",
        ].join(' && ');
        expect(build.env?.EVB_ANDROID_CHANNEL_QA?.replace(/\s+/gu, ' ').trim()).toBe('${{ ' + eligibility + ' }}');
        expect(step('Checkout')?.with?.['fetch-depth']).toBe("${{ env.EVB_ANDROID_CHANNEL_QA == 'true' && '0' || '1' }}");
        expect(step('Checkout')?.with?.['persist-credentials']).toBe(false);
        expect(build['timeout-minutes']).toBe(30);
        expect(job('android_e2e')['timeout-minutes']).toBe(22);
        expect(job('gates_ok').needs).toEqual(expect.arrayContaining(['android_build', 'android_e2e']));
        expect(build.needs).toEqual(['changed_areas', 'build_wasm']);
        expect(build.if).toContain("contains(fromJSON(needs.changed_areas.outputs.selected), 'android_build')");
        expect(JSON.stringify(build)).not.toMatch(
            /secrets[.[]|secrets:\s*inherit|ANDROID_KEYSTORE|ANDROID_KEY_PASSWORD|ANDROID_OTA_SIGNING_KEY/u,
        );
    });

    it('preserves the ordinary APKs and WASM transfer path, stamping only the synthetic fixture', () => {
        const normal = step('Build the shared Android web bundle');
        const fixture = step(fixtureStep);
        expect(normal?.run).toContain('node scripts/build-android-web.mjs --consume-wasm-transfer');
        expect(normal?.env?.EVB_APP_VERSION).toBeUndefined();
        expect(fixture?.run).toBe(normal?.run);
        expect(fixture?.env).toEqual({ EVB_APP_VERSION: '0.1.606' });
        const upload = after('Upload debug Android APK for the AOSP smoke');
        const nightly = after('Test Android Nightly identity and update isolation');
        expect(upload).toBeGreaterThan(0);
        expect(nightly).toBeGreaterThan(upload);
        expect(after(fixtureStep)).toBeGreaterThan(nightly);
        expect(build.steps.slice(after(fixtureStep)).map((entry) => entry.if)).toEqual([guard, guard, guard, guard]);
    });

    it('stages only the public .605 ZIP outside the checkout for the disposable x64 case', () => {
        const stage = step('Stage the pinned public Stable .605 fixture')?.run ?? '';
        const launch = step('Exercise real consent and retained data on a disposable x64 AVD')?.run ?? '';
        expect(stage).toContain('https://github.com/evb0110/evb-viewer/releases/download/v0.1.605/EVB-Viewer-0.1.605-android-web.zip');
        expect(stage).toContain('fixture="$RUNNER_TEMP/evb-qa-605-web.zip"');
        expect(launch).toContain('bash scripts/android/run-emulator-smoke.sh --channel-switch "$RUNNER_TEMP/evb-qa-605-web.zip"');
        const smoke = readFileSync('scripts/android/run-emulator-smoke.sh', 'utf8');
        expect(smoke).toContain('4f8f454b7dd23d9cda11d44533fb6b4dab5107e33b2dc7d60e5bb68bf44be586');
        expect(smoke).toContain('bash scripts/android/qaChannelSwitch.sh --run-x64-supplement');
    });
});
