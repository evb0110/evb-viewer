import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { describe, expect, it } from 'vitest';
import { MAIN_BIN_ID, parseTestList, planShards, verifyParts } from '../../../scripts/ci/desktop-test-shards.mjs';

const SLOWEST = [
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one',
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area',
    'workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back',
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place',
];

function sha256File(filePath: string): string {
    return createHash('sha256').update(readFileSync(filePath)).digest('hex');
}

function sampleTests(): Record<string, string[]> {
    const main: string[] = [
        ...SLOWEST,
        ...Array.from({ length: 20 }, (_, i) => `workspace::session::tests::case_${i}`),
        ...Array.from({ length: 10 }, (_, i) => `workspace::session::tests::recovery::rec_${i}`),
        ...Array.from({ length: 10 }, (_, i) => `store::installed::tests::inst_${i}`),
        ...Array.from({ length: 10 }, (_, i) => `viewport::input::gesture_tests::gest_${i}`),
        ...Array.from({ length: 8 }, (_, i) => `viewport::controls::view::view_${i}`),
        ...Array.from({ length: 8 }, (_, i) => `viewport::editor::note::note_${i}`),
    ];
    return {
        [MAIN_BIN_ID]: main,
        'evb-desktop:lib:evb-desktop': ['lib_a', 'lib_b'],
        'evb-updater:test:selector': ['sel_a'],
    };
}

describe('desktop-test-shards', () => {
    it('parses libtest --list terse output', () => {
        expect(parseTestList('a::one: test\nb::two: test\nc::bench: benchmark\na::one: test\n')).toEqual(['a::one', 'b::two']);
    });

    it('partitions every test exactly once, and spreads the slowest tests', () => {
        const plan = planShards(sampleTests(), 5);
        const allAssigned = plan.testLanes.flatMap((lane) => plan.lanes[lane] ?? []).sort();
        expect(allAssigned).toEqual(plan.allTests);
        expect(new Set(allAssigned).size).toBe(plan.allTests.length);

        const lanes = SLOWEST.map((t) => plan.testLanes.find((lane) => plan.lanes[lane]?.includes(`${MAIN_BIN_ID}::${t}`)));
        expect(lanes).not.toContain(undefined);
        expect(new Set(lanes).size).toBe(SLOWEST.length);

        expect(plan.lanes['part-1']).toContain('evb-desktop:lib:evb-desktop::lib_a');
        expect(plan.lanes['part-1']).toContain('evb-updater:test:selector::sel_a');
    });

    it('keeps slow and ordinary tests within one reservation and runs every requested case', () => {
        const tmp = mkdtempSync(path.join(os.tmpdir(), 'desktop-shards-booking-'));
        try {
            const script = path.resolve('scripts/ci/desktop-test-shards.mjs');
            const exe = path.join(tmp, 'tests');
            const names = [...SLOWEST.slice(2), 'ordinary::one', 'ordinary::two'];
            writeFileSync(
                exe,
                `#!/usr/bin/env node
const args = process.argv.slice(2);
const threads = args.find(arg => arg.startsWith('--test-threads='));
const slots = Number(threads ? threads.split('=')[1] : process.env.RUST_TEST_THREADS);
const cases = args.filter(arg => !arg.startsWith('-'));
console.log('slots ' + slots);
for (const name of cases) console.log('case ' + name);
const from = Date.now();
while (Date.now() - from < 40);
console.log('span ' + from + ' ' + Date.now());
console.log('test result: ok. ' + cases.length + ' passed; 0 failed; 0 ignored;');
`,
            );
            const sha = sha256File(exe);
            writeFileSync(
                path.join(tmp, 'meta.json'),
                JSON.stringify({ mainSha256: sha, binaries: [{ id: MAIN_BIN_ID, relPath: 'tests', sha256: sha }] }),
            );
            mkdirSync(path.join(tmp, 'lanes'));
            for (const [lane, slots] of [
                ['part-1', 1],
                ['part-2', 2],
                ['part-3', 3],
            ] as const) {
                writeFileSync(path.join(tmp, 'lanes', lane + '.txt'), names.map((name) => MAIN_BIN_ID + '::' + name).join('\n'));
                const output = execFileSync(process.execPath, [script, 'run', lane, tmp, tmp, '', path.join(tmp, lane + '.json')], {
                    encoding: 'utf8',
                    env: { ...process.env, AGENT_ENV_BOOKED: '1', RUST_TEST_THREADS: String(slots) },
                });
                expect([...output.matchAll(/^slots (\d+)$/gmu)].every((match) => match[1] === '1')).toBe(true);
                const spans = [...output.matchAll(/^span (\d+) (\d+)$/gmu)].map((match) => [Number(match[1]), Number(match[2])] as const);
                const atOnce = spans.map(([at]) => spans.filter(([from, to]) => from <= at && at < to).length);
                expect(Math.max(...atOnce)).toBeLessThanOrEqual(slots);
                expect([...output.matchAll(/^case (.*)$/gmu)].map((match) => match[1]).sort()).toEqual([...names].sort());
            }
        } finally {
            rmSync(tmp, { recursive: true, force: true });
        }
    });

    it('plans the parts of a Mac Nightly and runs each test in one of them', () => {
        const tmp = mkdtempSync(path.join(os.tmpdir(), 'desktop-shards-e2e-'));
        try {
            const desktopDir = path.join(tmp, 'desktop');
            const mainExe = path.join(desktopDir, 'target/x86_64-unknown-linux-gnu/debug/deps/evb_viewer_next-abc');
            const fpExe = path.join(desktopDir, 'target/x86_64-unknown-linux-gnu/debug/examples/fake-provider');
            mkdirSync(path.dirname(mainExe), { recursive: true });
            mkdirSync(path.dirname(fpExe), { recursive: true });
            const allNames = [...SLOWEST, 'alpha::t1', 'beta::t2', 'gamma::t3', 'delta::t4', 'ignored::skip_me'];
            writeFileSync(
                mainExe,
                `#!/usr/bin/env node
const args = process.argv.slice(2);
const all = ${JSON.stringify(allNames)};
const ignored = ['ignored::skip_me'];
if (args.includes('--list')) {
  const list = args.includes('--ignored') ? ignored : all;
  for (const n of list) console.log(n + ': test');
  process.exit(0);
}
const names = args.filter((a) => !a.startsWith('-'));
console.log('running ' + names.length + ' tests');
if (names.length > 1) {
  console.log('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out');
}
for (const n of names) console.log('test ' + n + ' ... ok');
console.log('test result: ok. ' + names.length + ' passed; 0 failed; 0 ignored; 0 measured; 0 filtered out');
`,
            );
            chmodSync(mainExe, 0o755);
            writeFileSync(fpExe, '#!/bin/sh\nexit 0\n');
            chmodSync(fpExe, 0o755);

            const jsonFile = path.join(tmp, 'build.jsonl');
            writeFileSync(
                jsonFile,
                [
                    JSON.stringify({
                        reason: 'compiler-artifact',
                        package_id: 'path+file:///repo/desktop#evb-desktop@0.1.0',
                        target: { name: 'evb-viewer-next', kind: ['bin'] },
                        profile: { test: true },
                        executable: mainExe,
                    }),
                    JSON.stringify({
                        reason: 'compiler-artifact',
                        package_id: 'path+file:///repo/desktop#evb-desktop@0.1.0',
                        target: { name: 'fake-provider', kind: ['example'] },
                        profile: { test: false },
                        executable: fpExe,
                    }),
                ].join('\n'),
            );

            const script = path.resolve('scripts/ci/desktop-test-shards.mjs');
            const stageDir = path.join(tmp, 'stage');
            execFileSync(process.execPath, [script, 'plan', desktopDir, stageDir, jsonFile], { env: { ...process.env, PARTS: '3' } });

            const runner = [script, 'cargo-runner'];
            // Other Cargo targets still execute and propagate failures.
            expect(() => execFileSync(process.execPath, [...runner, process.execPath, '-e', 'process.exit(1)'])).toThrow();

            const passed: string[] = [];
            for (const lane of ['part-1', 'part-2', 'part-3']) {
                const runDesktop = path.join(tmp, `run-parts-${lane}`, 'desktop');
                mkdirSync(runDesktop, { recursive: true });
                const receipt = path.join(tmp, `${lane}.json`);
                const [plan, program] = [path.join(stageDir, 'plan'), path.join(stageDir, 'program', 'desktop-tests')];
                execFileSync(process.execPath, [script, 'run', lane, plan, runDesktop, program, receipt]);
                passed.push(...(JSON.parse(readFileSync(receipt, 'utf8')) as { passed: string[] }).passed);
            }
            expect(passed.sort()).toEqual(
                allNames
                    .filter((name) => name !== 'ignored::skip_me')
                    .map((name) => `${MAIN_BIN_ID}::${name}`)
                    .sort(),
            );
        } finally {
            rmSync(tmp, { recursive: true, force: true });
        }
    });

    it('accepts parts only if every named test is in exactly one', () => {
        const all = ['a', 'b', 'c', 'd'];
        const one = { all, passed: ['a', 'c'], ignored: ['d'] };
        const two = { all, passed: ['b'], ignored: [] };
        expect(verifyParts([one, two])).toBe('4 tests, each in exactly one of 2 parts, 1 ignored');
        expect(() => verifyParts([one, { ...two, passed: ['a'] }])).toThrow('Not every test is in exactly one part');
        expect(() => verifyParts([one, { ...two, passed: ['b', 'c'] }])).toThrow('Not every test is in exactly one part');
        expect(() => verifyParts([{ ...one, ignored: [] }, two])).toThrow('Not every test is in exactly one part');
        expect(() => verifyParts([one, { ...two, all: ['a', 'b'] }])).toThrow('do not name the same tests');
        expect(() => verifyParts([one, { ...two, passed: [] }])).toThrow('ran no tests');
    });
});
