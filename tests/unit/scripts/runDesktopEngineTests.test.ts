import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    assertEngineTestSelection,
    ENGINE_TEST_CASES,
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
function run(program: string, tools: readonly string[] = ['evb-engine', 'evb-windows-job-launcher'], env = process.env) {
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
        { encoding: 'utf8', env },
    );
}

const selected = [...ENGINE_TEST_MODULES.map((module) => `${module}::works`), ...ENGINE_TEST_CASES];
const list = selected.map((name) => `${name}: test`).join('\\n');
const passes = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out';

describe('desktop engine tests', () => {
    it('reads the names and refuses a module without tests', () => {
        const names = readTestNames('a::b: test\r\nc: benchmark\n\n1 test, 1 benchmark\n');
        expect(names).toEqual(['a::b']);
        expect(() => assertEngineTestSelection(names)).toThrow('pilot_edit::page_process_tests');
        const required = ENGINE_TEST_CASES[0]!;
        expect(() => assertEngineTestSelection([...selected.filter((name) => name !== required), `${required}_other`])).toThrow(required);
    });

    it('counts a program that ran no test as red', () => {
        expect(ranOneTest({ status: 0, stdout: `running 1 test\n${passes}` })).toBe(true);
        expect(ranOneTest({ status: 0, stdout: 'test result: ok. 0 passed; 0 failed; 0 ignored' })).toBe(false);
        expect(ranOneTest({ status: 0, stdout: 'test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured' })).toBe(false);
        expect(
            ranOneTest({
                status: 0,
                stdout: `${passes}\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured`,
            }),
        ).toBe(false);
        expect(ranOneTest({ status: null, stdout: passes })).toBe(false);
    });

    describe.skipIf(process.platform === 'win32')('as a command', () => {
        const program = (body: string) => `case "$*" in *--list*) printf '${list}\\n' ;; *) ${body} ;; esac`;

        it('passes when every test ran', () => {
            const result = run(program(`[ -d "$EVB_PAGES_CHECK_DIR" ] && [ -d "$EVB_NEXT_STORE_DIR" ] && echo '${passes}'`));
            expect(result.stderr).toBe('');
            expect(result.status).toBe(0);
            expect(result.stdout).toContain(`${selected.length} of ${selected.length} engine tests passed`);
        });

        it.each(['1', '4'])('respects a booking of %s and runs stop-timing tests last and alone', (slots) => {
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
            const result = run(body, undefined, { ...process.env, AGENT_ENV_BOOKED: '1', RUST_TEST_THREADS: slots });
            expect(result.stderr).toBe('');
            expect(result.status).toBe(0);
            const total = selected.length + 1;
            expect(result.stdout).toContain(`${total} of ${total} engine tests passed`);
            const lines = result.stdout.split('\n').filter((line) => line.startsWith('ok '));
            expect(lines.at(-1)).toContain(serialName);
            const events = readFileSync(path.join(roots[0]!, 'work/order.log'), 'utf8').trim().split('\n');
            expect(events.slice(-2)).toEqual([`start ${serialName}`, `end ${serialName}`]);
            let active = 0;
            for (const event of events) {
                active += event.startsWith('start ') ? 1 : -1;
                expect(active).toBeLessThanOrEqual(Number(slots));
            }
            expect(active).toBe(0);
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
