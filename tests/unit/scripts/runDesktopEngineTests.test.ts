import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    assertNoTestsAreMissing,
    ENGINE_TESTS,
    ranOneTest,
    readTestNames,
} from '../../../scripts/ci/run-desktop-engine-tests.mjs';

const SCRIPT = path.resolve(process.cwd(), 'scripts/ci/run-desktop-engine-tests.mjs');
const roots: string[] = [];

afterEach(() => {
    for (const root of roots.splice(0)) {
        rmSync(root, { recursive: true, force: true });
    }
});

/** Runs the script with a shell script in place of the test program. */
function run(program: string, tools: readonly string[] = ['evb-engine', 'evb-windows-job-launcher']) {
    const root = mkdtempSync(path.join(tmpdir(), 'engine-tests-'));
    roots.push(root);
    mkdirSync(path.join(root, 'tools'));
    for (const tool of tools) {
        writeFileSync(path.join(root, 'tools', tool), '');
    }
    const file = path.join(root, 'program');
    writeFileSync(file, `#!/bin/sh\n${program}\n`);
    chmodSync(file, 0o755);
    return spawnSync(
        process.execPath,
        [SCRIPT, '--program', file, '--tools', path.join(root, 'tools'), '--work', path.join(root, 'work')],
        { encoding: 'utf8' },
    );
}

const list = ENGINE_TESTS.map((start) => `${start}works: test`).join('\\n');
const passes = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out';

describe('desktop engine tests', () => {
    it('reads the names and refuses a list that lacks some', () => {
        const names = readTestNames('a::b: test\r\nc: benchmark\n\n1 test, 1 benchmark\n');
        expect(names).toEqual(['a::b']);
        expect(() => assertNoTestsAreMissing(names)).toThrow('pilot_edit::page_process_tests');
        const edits = ENGINE_TESTS.filter((start) => start.startsWith('pilot_edit::')).map((start) => `${start}works`);
        const searchTool = 'search::tests::worker_answers';
        expect(() => assertNoTestsAreMissing([...edits, searchTool])).toThrow('search::tests::real_engine_');
    });

    it('counts a program that ran no test as red', () => {
        expect(ranOneTest({ status: 0, stdout: `running 1 test\n${passes}` })).toBe(true);
        expect(ranOneTest({ status: 0, stdout: 'test result: ok. 0 passed; 0 failed; 0 ignored' })).toBe(false);
        expect(ranOneTest({ status: null, stdout: passes })).toBe(false);
    });

    describe.skipIf(process.platform === 'win32')('as a command', () => {
        const program = (body: string) => `case "$*" in *--list*) printf '${list}\\n' ;; *) ${body} ;; esac`;

        it('passes when every test ran', () => {
            const result = run(program(`[ -d "$EVB_PAGES_CHECK_DIR" ] && [ -d "$EVB_NEXT_STORE_DIR" ] && echo '${passes}'`));
            expect(result.stderr).toBe('');
            expect(result.status).toBe(0);
            expect(result.stdout).toContain(`${ENGINE_TESTS.length} of ${ENGINE_TESTS.length} engine tests passed`);
        });

        it.each([
            [
                'a red test',
                program(`case "$1" in *combine*) exit 101 ;; *) echo '${passes}' ;; esac`),
                undefined,
                'combine_process_tests::works',
            ],
            ['tests that did not run', program('echo "test result: ok. 0 passed; 0 failed;"'), undefined, 'Engine tests failed'],
            ['an empty list', 'exit 0', undefined, 'has no engine tests'],
            ['a missing engine', program(`echo '${passes}'`), ['evb-windows-job-launcher'], 'evb-engine is missing'],
        ])('ends red for %s', (_case, body, tools, message) => {
            const result = run(body, tools);
            expect(result.status).toBe(1);
            expect(result.stderr).toContain(message);
        });
    });
});
