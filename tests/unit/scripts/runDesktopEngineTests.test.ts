import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { exclusionsFor, ranOneTest, readTestNames, selectEngineTests } from '../../../scripts/ci/run-desktop-engine-tests.mjs';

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
    for (const folder of ['ocr', 'scan']) {
        mkdirSync(path.join(root, 'fixtures', folder), { recursive: true });
    }
    const file = path.join(root, 'program');
    writeFileSync(file, `#!/bin/sh\n${program}\n`);
    chmodSync(file, 0o755);
    return spawnSync(
        process.execPath,
        [
            SCRIPT,
            '--program',
            file,
            '--tools',
            path.join(root, 'tools'),
            '--fixtures',
            path.join(root, 'fixtures'),
            '--work',
            path.join(root, 'work'),
        ],
        { encoding: 'utf8' },
    );
}

const excluded = (windows: boolean) => Object.keys(exclusionsFor(windows));
const list = [...excluded(false), 'save::a_new_test', 'combine::works'].map((name) => `${name}: test`).join('\\n');
const passes = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out';

describe('desktop engine tests', () => {
    it('reads the names', () => {
        expect(readTestNames('a::b: test\r\nc: benchmark\n\n1 test, 1 benchmark\n')).toEqual(['a::b']);
    });

    it.each([true, false])('runs every ignored test without a named reason to stay out (Windows: %s)', (windows) => {
        const names = excluded(windows);
        const included = [
            'viewport::reader::tests::reads_a_page',
            'roundtrip::adapter_saves_a_copy',
            'application::instance::predecessor::posix::tests::a_new_test',
            ...(windows ? ['assistant::process::tree_process_tests::ending_a_run_ends_what_its_child_started_too'] : []),
        ];
        expect(selectEngineTests([...names, ...included], exclusionsFor(windows))).toEqual(included);
        expect(() => selectEngineTests([...names.slice(1), 'save::a_new_test'], exclusionsFor(windows))).toThrow('are gone');
        expect(() => selectEngineTests(names, exclusionsFor(windows))).toThrow('no engine tests');
    });

    it('counts a program that ran no test as red', () => {
        expect(ranOneTest({ status: 0, stdout: `running 1 test\n${passes}` })).toBe(true);
        expect(ranOneTest({ status: 0, stdout: 'test result: ok. 0 passed; 0 failed; 0 ignored' })).toBe(false);
        expect(ranOneTest({ status: null, stdout: passes })).toBe(false);
    });

    describe.skipIf(process.platform === 'win32')('as a command', () => {
        const program = (body: string) => `case "$*" in *--list*) printf '${list}\\n' ;; *) ${body} ;; esac`;

        it('passes when every test ran', () => {
            const result = run(
                program(
                    `[ -d "$EVB_PAGES_CHECK_DIR" ] && [ -d "$EVB_SCAN_CHECK_DIR" ] && [ -d "$EVB_NEXT_STORE_DIR" ] && echo '${passes}'`,
                ),
            );
            expect(result.stderr).toBe('');
            expect(result.status).toBe(0);
            expect(result.stdout).toContain('2 of 2 engine tests passed');
        });

        it.each([
            ['a red test', program(`case "$1" in *combine*) exit 101 ;; *) echo '${passes}' ;; esac`), undefined, 'combine::works'],
            ['tests that did not run', program('echo "test result: ok. 0 passed; 0 failed;"'), undefined, 'Engine tests failed'],
            ['an empty list', 'exit 0', undefined, 'are gone'],
            ['a missing engine', program(`echo '${passes}'`), ['evb-windows-job-launcher'], 'evb-engine is missing'],
        ])('ends red for %s', (_case, body, tools, message) => {
            const result = run(body, tools);
            expect(result.status).toBe(1);
            expect(result.stderr).toContain(message);
        });
    });
});
