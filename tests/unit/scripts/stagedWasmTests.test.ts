import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { parse } from 'yaml';
import { STAGED_WASM_TEST_DIRECTORY, STAGED_WASM_TESTS, stagedWasmTestArguments } from '@scripts/ci/staged-wasm-tests.mjs';
import { writeUnstagedBrowserWasmMap } from '@scripts/stage-browser-wasm.mjs';
import { vitestProjects } from '../../../vitest.shared.config';

interface IWorkflow {
    jobs: Record<string, { steps?: { run?: string }[] }>;
}

const GENERATED_MAP = 'app/platform/browser/browserWasmAssets.generated.json';

describe('staged WASM tests', () => {
    it('lists only test files that exist, each once', () => {
        expect(STAGED_WASM_TESTS.filter((file) => !existsSync(file))).toEqual([]);
        expect(new Set(STAGED_WASM_TESTS).size).toBe(STAGED_WASM_TESTS.length);
    });

    it('runs every project whole: in the WASM job, or in a job without the WASM', () => {
        const workflow = parse(readFileSync('.github/workflows/ci.yml', 'utf8')) as IWorkflow;
        const runs = Object.values(workflow.jobs).flatMap(({ steps }) => (steps ?? []).map(({ run }) => run ?? ''));
        const projectsWithout = runs
            .filter((run) => run.startsWith('node scripts/ci/staged-wasm-tests.mjs without'))
            .flatMap((run) => [...run.matchAll(/--project (\S+)/gu)].map((match) => match[1]));
        const projectsOnly = stagedWasmTestArguments('only', []).filter((_, index, all) => all[index - 1] === '--project');

        // A new file in any other project runs in a `without` job, and fails there if it needs the WASM.
        expect(projectsOnly.filter((project) => !projectsWithout.includes(project))).toEqual(['integration-wasm']);
        expect(stagedWasmTestArguments('only', [])).toContain(STAGED_WASM_TEST_DIRECTORY);
        const wasmProject = vitestProjects.find((project) => project.test?.name === 'integration-wasm');
        expect(wasmProject?.test?.include).toEqual([`${STAGED_WASM_TEST_DIRECTORY}**/*.test.ts`]);
    });

    it('names every listed file for the WASM job', () => {
        expect(stagedWasmTestArguments('only', [])).toEqual(expect.arrayContaining([...STAGED_WASM_TESTS]));
        expect(stagedWasmTestArguments('without', ['--project', 'unit-app'])).toEqual(['--project', 'unit-app']);
        expect(() => stagedWasmTestArguments('all', [])).toThrow('Usage');
    });
});

describe('writeUnstagedBrowserWasmMap', () => {
    let root = '';

    beforeEach(() => {
        root = mkdtempSync(join(tmpdir(), 'evb-unstaged-wasm-'));
    });

    afterEach(() => {
        removeTemporaryDirectorySync(root);
    });

    it('writes a parseable map when no WASM is staged', () => {
        mkdirSync(join(root, 'app/platform/browser'), { recursive: true });
        writeUnstagedBrowserWasmMap(root);
        expect(JSON.parse(readFileSync(join(root, GENERATED_MAP), 'utf8'))).toEqual(expect.any(Object));
    });

    it('refuses to replace the map of a checkout that has the WASM staged', () => {
        mkdirSync(join(root, 'public/wasm'), { recursive: true });
        mkdirSync(join(root, 'app/platform/browser'), { recursive: true });
        writeFileSync(join(root, GENERATED_MAP), 'staged');
        expect(() => writeUnstagedBrowserWasmMap(root)).toThrow();
        expect(readFileSync(join(root, GENERATED_MAP), 'utf8')).toBe('staged');
    });
});
