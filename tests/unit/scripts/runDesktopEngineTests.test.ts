import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    planEngineTests,
    ranOneTest,
    readIgnoreNotes,
    readTestNames,
    selectEngineTests,
} from '../../../scripts/ci/run-desktop-engine-tests.mjs';

const SCRIPT = path.resolve(process.cwd(), 'scripts/ci/run-desktop-engine-tests.mjs');
const roots: string[] = [];

afterEach(() => {
    for (const root of roots.splice(0)) {
        rmSync(root, { recursive: true, force: true });
    }
});

const SOURCE = `
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn combines() {}
#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
#[cfg_attr(unix, serial)]
fn saves(cx: &mut TestAppContext) {}
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn scans_a_book() {}
#[test]
#[ignore = "started by another test"]
fn child() {}
#[test]
#[cfg_attr(
    windows,
    ignore = "requires evb-engine and evb-windows-job-launcher beside the test executable"
)]
fn ends_its_child() {}
#[test]
#[cfg_attr(not(windows), ignore = "requires evb-engine beside the test executable")]
#[cfg_attr(windows, ignore = "requires a headless picture renderer")]
fn draws_a_page() {}
#[test]
#[ignore]
fn silent() {}
`;

/** Runs the script with a shell script in place of the test program. */
function run(program: string, tools: readonly string[] = ['evb-engine', 'evb-windows-job-launcher']) {
    const root = mkdtempSync(path.join(tmpdir(), 'engine-tests-'));
    roots.push(root);
    mkdirSync(path.join(root, 'tools'));
    mkdirSync(path.join(root, 'sources', 'deep'), { recursive: true });
    writeFileSync(path.join(root, 'sources', 'deep', 'tests.rs'), SOURCE);
    for (const tool of tools) {
        writeFileSync(path.join(root, 'tools', tool), '');
    }
    const file = path.join(root, 'program');
    writeFileSync(file, `#!/bin/sh\n${program}\n`);
    chmodSync(file, 0o755);
    return spawnSync(
        process.execPath,
        [
            SCRIPT,
            ...['--program', file, '--tools', path.join(root, 'tools')],
            ...['--work', path.join(root, 'work'), '--sources', path.join(root, 'sources')],
        ],
        { encoding: 'utf8' },
    );
}

const list = ['a::combines', 'b::saves', 'b::scans_a_book', 'c::child'].map((name) => `${name}: test`).join('\\n');
const passes = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out';

describe('desktop engine tests', () => {
    it('runs every test whose note asks only for what the lane gives', () => {
        const root = mkdtempSync(path.join(tmpdir(), 'engine-notes-'));
        roots.push(root);
        writeFileSync(path.join(root, 'tests.rs'), SOURCE);
        const notes = readIgnoreNotes(root);
        const names = readTestNames(
            'a::combines: test\r\nb::saves: test\nb::scans_a_book: test\nc::child: test\nd: benchmark\n\n4 tests\n',
        );
        expect(selectEngineTests(names, notes, 'linux')).toEqual(['a::combines', 'b::saves']);
        expect(selectEngineTests(['c::ends_its_child'], notes, 'win32')).toEqual(['c::ends_its_child']);
        expect(planEngineTests([...names, 'd::draws_a_page'], notes, 'linux')).toEqual({
            selected: ['a::combines', 'b::saves', 'd::draws_a_page'],
            omitted: [],
        });
        expect(planEngineTests([...names, 'd::draws_a_page'], notes, 'win32')).toEqual({
            selected: ['a::combines', 'b::saves'],
            omitted: [{ name: 'd::draws_a_page', note: 'requires a headless picture renderer' }],
        });
        expect(() => selectEngineTests([...names, 'd::silent'], notes, 'linux')).toThrow('d::silent');
        expect(() => selectEngineTests(['c::child'], notes, 'linux')).toThrow('no engine tests');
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
            expect(result.stdout).toContain('2 of 2 engine tests passed');
        });

        it.each([
            ['a red test', program(`case "$1" in *combines*) exit 101 ;; *) echo '${passes}' ;; esac`), undefined, 'a::combines'],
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
