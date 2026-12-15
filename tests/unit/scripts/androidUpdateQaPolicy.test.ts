import { readFileSync } from 'node:fs';
import { getStaticYAMLValue, parseYAML } from 'yaml-eslint-parser';
import { describe, expect, it } from 'vitest';
import { cast } from '@tests/helpers/cast';

interface IWorkflowStep {
    name?: string;
    env?: Record<string, string>;
    if?: string;
    run?: string;
}

interface IWorkflowJob {
    if?: string;
    needs: string[];
    permissions?: Record<string, string>;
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
const supplement = job('android_update_qa');
const step = (job: IWorkflowJob, name: string) => job.steps.find((entry) => entry.name === name);
const normalize = (value: string) => value.replace(/\s+/gu, ' ').trim();

describe('hosted Android channel QA policy', () => {
    it('opts in on trusted land PRs and requires the same check in gates_ok', () => {
        const eligibility = [
            "github.event_name == 'pull_request'",
            '!github.event.pull_request.draft',
            'github.event.pull_request.head.repo.id == github.event.repository.id',
            "contains(github.event.pull_request.labels.*.name, 'land')",
            "contains(github.event.pull_request.body, '[android-update-qa]')",
            "(github.event.action != 'labeled' || github.event.label.name == 'land')",
        ].join(' && ');
        const verdict = step(job('gates_ok'), 'Require an opted-in Android update QA pass');
        expect(normalize(supplement.if ?? '')).toContain(eligibility);
        expect(normalize(verdict?.if ?? '')).toBe(`\${{ ${eligibility} }}`);
        expect(verdict?.env?.ANDROID_UPDATE_QA_RESULT).toBe('${{ needs.android_update_qa.result }}');
        expect(job('gates_ok').needs).toContain('android_update_qa');
        const stepNames = job('gates_ok').steps.map(({ name }) => name);
        expect(stepNames.indexOf('Require an opted-in Android update QA pass')).toBeLessThan(
            stepNames.indexOf('Require every applicable gate'),
        );
        expect(supplement.permissions).toEqual({ actions: 'read', contents: 'read', attestations: 'read' });
    });

    it('uses the canonical browser WASM input and only stamps the synthetic channel-aware bundle', () => {
        const ordinary = job('android_build');
        expect(supplement.needs).toEqual(['changed_areas', 'build_wasm']);
        for (const name of [
            'Restore cached browser WASM',
            'Verify cached browser WASM',
            'Download browser WASM builds',
            'Verify and restore browser WASM',
        ]) {
            expect(step(ordinary, name)).toBeDefined();
            expect(step(supplement, name)).toEqual(step(ordinary, name));
        }
        const qaBuild = step(supplement, 'Build the shared Android web bundle');
        const normalBuild = step(ordinary, 'Build the shared Android web bundle');
        expect(qaBuild?.run).toBe(normalBuild?.run);
        expect(qaBuild?.env).toEqual({ EVB_APP_VERSION: '0.1.606' });
        expect(normalBuild?.env?.EVB_APP_VERSION).toBeUndefined();
    });

    it('stages the public historical fixture outside the checkout and uses the same absolute runner path', () => {
        const stage = step(supplement, 'Stage the pinned public Stable .605 fixture')?.run ?? '';
        const launch = step(supplement, 'Exercise real consent and retained data on a disposable x64 AVD')?.run ?? '';
        expect(stage).toContain('https://github.com/evb0110/evb-viewer/releases/download/v0.1.605/EVB-Viewer-0.1.605-android-web.zip');
        expect(stage).toContain('fixture="$RUNNER_TEMP/evb-qa-605-web.zip"');
        expect(launch).toContain('bash scripts/android/run-channel-emulator.sh "$RUNNER_TEMP/evb-qa-605-web.zip"');
    });
});
