import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    assertEveryModuleHasTests,
    ENGINE_TEST_MODULES,
    ranOneTest,
    readTestNames,
    SERIAL_ENGINE_TESTS,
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

const list = ENGINE_TEST_MODULES.map((module) => `${module}::works: test`).join('\\n');
const passes = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out';

describe('desktop engine tests', () => {
    it('reads the names and refuses a module without tests', () => {
        const names = readTestNames('a::b: test\r\nc: benchmark\n\n1 test, 1 benchmark\n');
        expect(names).toEqual(['a::b']);
        expect(() => assertEveryModuleHasTests(names)).toThrow('pilot_edit::page_process_tests');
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
            expect(result.stdout).toContain(`${ENGINE_TEST_MODULES.length} of ${ENGINE_TEST_MODULES.length} engine tests passed`);
        });

        it('runs stop-timing tests alone at the end after parallel tests finish', () => {
            const serialName = SERIAL_ENGINE_TESTS[0]!;
            const withSerial = `${list}\\n${serialName}: test`;
            const body = `case "$*" in
                *--list*) printf '${withSerial}\\n' ;;
                *)
                    echo "start $1" >> "$EVB_PAGES_CHECK_DIR/../../order.log"
                    if [ "$1" != "${serialName}" ]; then sleep 0.05; fi
                    echo "end $1" >> "$EVB_PAGES_CHECK_DIR/../../order.log"
                    echo '${passes}'
                ;;
            esac`;
            const result = run(body);
            expect(result.stderr).toBe('');
            expect(result.status).toBe(0);
            const total = ENGINE_TEST_MODULES.length + 1;
            expect(result.stdout).toContain(`${total} of ${total} engine tests passed`);
            const lines = result.stdout.split('\n').filter((line) => line.startsWith('ok '));
            expect(lines.at(-1)).toContain(serialName);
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
