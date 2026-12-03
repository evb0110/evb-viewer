import {execFileSync} from 'node:child_process';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {describe, expect, it} from 'vitest';
import {getStaticYAMLValue, parseYAML} from 'yaml-eslint-parser';
import {assertGithubActionsYamlSyntax, checkGithubActionsSyntax} from '@scripts/checkGithubActionsSyntax';

const PINNED_ACTION_PATTERN = /uses:\s*([\w.-]+\/[\w./-]+)@([0-9a-f]{40})\b/gu;

interface IShellStep {
    id?: string;
    name?: string;
    run: string;
}

async function readConfiguration<T>(file: string) {
    return getStaticYAMLValue(parseYAML(await readFile(file, 'utf8'))) as T;
}

describe('GitHub Actions YAML syntax', () => {
    it('parses every checked-in workflow and composite action', async () => {
        const files = await checkGithubActionsSyntax();

        expect(files).toContain(join('.github', 'workflows', 'ci.yml'));
        expect(files).toContain(join('.github', 'workflows', 'release.yml'));
        expect(files).toContain(join('.github', 'actions', 'upload-electron-e2e-artifacts', 'action.yml'));
    });

    it.skipIf(process.platform === 'win32')('uses a warmed Ubuntu package group with the tools each Electron lane needs', async () => {
        const {jobs: ciJobs} = await readConfiguration<{jobs: {electron_e2e: {steps: IShellStep[]}}}>('.github/workflows/ci.yml');
        const {jobs: nightlyJobs} = await readConfiguration<{
            jobs: {warm_ubuntu_dependency_caches: {strategy: {matrix: {group: string[]}}}};
        }>('.github/workflows/ci-nightly.yml');
        const {runs} = await readConfiguration<{runs: {steps: IShellStep[]}}>('.github/actions/setup-ci-env/action.yml');
        const selectGroup = ciJobs.electron_e2e.steps.find((step) => step.id === 'apt-group')!.run;
        const installGroup = runs.steps.find((step) => step.name === 'Install Ubuntu package group')!.run;
        const warmedGroups = nightlyJobs.warm_ubuntu_dependency_caches.strategy.matrix.group;

        const pdfTools = ['poppler-utils', 'qpdf'];
        const packagesByLane = {
            'e2e-annotations': [...pdfTools, 'imagemagick'],
            'e2e-documents': pdfTools,
            'e2e-drawing': [...pdfTools, '--playwright-chromium', 'ffmpeg'],
            'e2e-save': [...pdfTools, 'ffmpeg', 'xdotool'],
            'e2e-scan-cleanup': pdfTools,
            'e2e-smoke': pdfTools,
            'e2e-viewer': pdfTools,
        };
        const matrixOutput = execFileSync(process.execPath, ['scripts/electron-e2e-lanes.mjs'], {encoding: 'utf8'});
        expect(matrixOutput.trim()).toBe(`lanes=${JSON.stringify(Object.keys(packagesByLane))}`);

        const shellArgs = ['--noprofile', '--norc', '-eu', '-c'];
        const outputDir = await mkdtemp(join(tmpdir(), 'evb-gh-output-'));
        try {
            for (const [lane, packages] of Object.entries(packagesByLane)) {
                const githubOutput = join(outputDir, `${lane}.output`);
                execFileSync('bash', [...shellArgs, selectGroup], {
                    encoding: 'utf8',
                    env: {E2E_LANE: lane, GITHUB_OUTPUT: githubOutput},
                });
                const group = (await readFile(githubOutput, 'utf8')).trim().replace(/^group=/u, '');
                expect(warmedGroups, lane).toContain(group);

                // Observe the arguments without installing packages on the test host.
                const args = execFileSync('bash', [...shellArgs, `timeout() { shift; printf '%s\\n' "$@"; }\n${installGroup}`], {
                    encoding: 'utf8',
                    env: {APT_GROUP: group},
                })
                    .trim()
                    .split('\n');
                expect(args.slice(0, 3), lane).toEqual(['scripts/ci/apt-install.sh', '--cache-dir', '.cache/apt-debs']);
                expect(args.slice(3).sort(), lane).toEqual([...packages].sort());
            }
        } finally {
            await rm(outputDir, {force: true, recursive: true});
        }
    });

    it('reports the source location for an unquoted colon scalar regression', () => {
        expect(() =>
            assertGithubActionsYamlSyntax(
                ['name: Broken', 'jobs:', '  check:', '    steps:', '      - run: command --only-binary=:all: -r requirements.txt'].join(
                    '\n',
                ),
                '.github/workflows/broken.yml',
            ),
        ).toThrow(/\.github\/workflows\/broken\.yml:5:\d+:/u);
    });

    it('pins each action to one commit SHA across workflows and composite actions', async () => {
        const files = await checkGithubActionsSyntax();
        const pinsByAction = new Map<string, Map<string, string[]>>();
        for (const file of files) {
            const content = await readFile(file, 'utf8');
            for (const match of content.matchAll(PINNED_ACTION_PATTERN)) {
                const [, action, sha] = match;
                if (action === undefined || sha === undefined) {
                    continue;
                }
                const shas = pinsByAction.get(action) ?? new Map<string, string[]>();
                shas.set(sha, [...(shas.get(sha) ?? []), file]);
                pinsByAction.set(action, shas);
            }
        }

        expect(pinsByAction.get('actions/checkout')?.size).toBe(1);
        const divergent = [...pinsByAction]
            .filter(([, shas]) => shas.size > 1)
            .map(([action, shas]) => `${action}: ${[...shas].map(([sha, where]) => `${sha} (${where.join(', ')})`).join(' vs ')}`);
        expect(divergent).toEqual([]);
    });
});
