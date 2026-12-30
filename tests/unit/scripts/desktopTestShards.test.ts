import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { describe, expect, it } from 'vitest';
import {
    MAIN_BIN_ID,
    ROUNDTRIP_LANE,
    TEST_LANES,
    parseTestList,
    planShards,
    verifyReceipts,
} from '../../../scripts/ci/desktop-test-shards.mjs';

const SLOWEST = [
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one',
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area',
    'workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back',
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place',
];
const MAIN_SHA = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';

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

function makeReceipts(plan: ReturnType<typeof planShards>) {
    return [
        ...TEST_LANES.map((lane) => ({
            lane,
            mainSha256: MAIN_SHA,
            passed: plan.lanes[lane] ?? [],
            failed: [],
        })),
        {
            lane: ROUNDTRIP_LANE,
            mainSha256: MAIN_SHA,
            scenarios: 141,
            failedCount: 0,
        },
    ];
}

describe('desktop-test-shards', () => {
    it('parses libtest --list terse output', () => {
        expect(parseTestList('a::one: test\nb::two: test\nc::bench: benchmark\na::one: test\n')).toEqual(['a::one', 'b::two']);
    });

    it('partitions every test exactly once, and spreads the slowest tests', () => {
        const plan = planShards(sampleTests());
        const allAssigned = TEST_LANES.flatMap((lane) => plan.lanes[lane] ?? []).sort();
        expect(allAssigned).toEqual(plan.allTests);
        expect(new Set(allAssigned).size).toBe(plan.allTests.length);

        const lanes = SLOWEST.map((t) => TEST_LANES.find((lane) => plan.lanes[lane]?.includes(`${MAIN_BIN_ID}::${t}`)));
        expect(lanes).not.toContain(undefined);
        expect(new Set(lanes).size).toBe(SLOWEST.length);

        expect(plan.lanes['shard-1']).toContain('evb-desktop:lib:evb-desktop::lib_a');
        expect(plan.lanes['shard-1']).toContain('evb-updater:test:selector::sel_a');
    });

    it('balances N parallel parts with roundtrip load on part-1 and verifies exact-once coverage', () => {
        for (const partCount of [3, 4]) {
            const plan = planShards(sampleTests(), { partCount, roundtripWeightMs: 150_000 });
            expect(plan.testLanes).toEqual(Array.from({ length: partCount }, (_, i) => `part-${i + 1}`));
            const allAssigned = plan.testLanes.flatMap((lane) => plan.lanes[lane] ?? []).sort();
            expect(allAssigned).toEqual(plan.allTests);
            expect(new Set(allAssigned).size).toBe(plan.allTests.length);
            // part-1 carries the released-roundtrip offset, so layout tests spread across the other parts.
            const layoutLanes = SLOWEST.slice(0, 2).map((t) =>
                plan.testLanes.find((lane) => (plan.lanes[lane] ?? []).includes(`${MAIN_BIN_ID}::${t}`)),
            );
            expect(layoutLanes[0]).not.toBe('part-1');
            expect(layoutLanes[1]).not.toBe('part-1');
            expect(layoutLanes[0]).not.toBe(layoutLanes[1]);

            const receipts = [
                ...plan.testLanes.map((lane) => ({
                    lane,
                    mainSha256: MAIN_SHA,
                    passed: plan.lanes[lane] ?? [],
                    failed: [],
                })),
                { lane: ROUNDTRIP_LANE, mainSha256: MAIN_SHA, scenarios: 141, failedCount: 0 },
            ];
            const summary = verifyReceipts({
                allTests: plan.allTests,
                mainSha256: MAIN_SHA,
                receipts,
                expectedMainSha256: MAIN_SHA,
                testLanes: plan.testLanes,
            });
            expect(summary.uniquePassed).toBe(plan.allTests.length);
        }
    });

    it('fails closed on missing, doubled, empty, unexpected, cancelled, or SHA-mismatched receipts', () => {
        const plan = planShards(sampleTests());
        const base = makeReceipts(plan);
        const ok = verifyReceipts({
            allTests: plan.allTests,
            mainSha256: MAIN_SHA,
            receipts: base,
            expectedMainSha256: MAIN_SHA,
        });
        expect(ok.uniquePassed).toBe(plan.allTests.length);
        expect(ok.roundtripScenarios).toBe(141);

        expect(() =>
            verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: base.filter((r) => r.lane !== 'shard-3') }),
        ).toThrow('Missing receipt for lane: shard-3');

        expect(() =>
            verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: base.filter((r) => r.lane !== 'shard-5') }),
        ).toThrow('Missing receipt for lane: shard-5');

        expect(() =>
            verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: base.filter((r) => r.lane !== ROUNDTRIP_LANE) }),
        ).toThrow('Missing receipt for lane: roundtrip');

        const emptyLane = base.map((r) => (r.lane === 'shard-2' ? { ...r, passed: [] } : r));
        expect(() => verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: emptyLane })).toThrow(
            'Lane shard-2 failed or ran zero tests',
        );

        const missingOne = base.map((r) => (r.lane === 'shard-1' && 'passed' in r ? { ...r, passed: r.passed.slice(1) } : r));
        expect(() => verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: missingOne })).toThrow('Missing 1 test(s)');

        const dupTest = plan.lanes['shard-1']?.[0] ?? '';
        const doubled = base.map((r) => (r.lane === 'shard-2' && 'passed' in r ? { ...r, passed: [...r.passed, dupTest] } : r));
        expect(() => verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: doubled })).toThrow('Doubled test');

        const badRtSha = base.map((r) => (r.lane === ROUNDTRIP_LANE ? { ...r, mainSha256: 'deadbeef' } : r));
        expect(() => verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: badRtSha })).toThrow(
            'Invalid roundtrip receipt or SHA',
        );

        const badShardSha = base.map((r) => (r.lane === 'shard-1' ? { ...r, mainSha256: 'deadbeef' } : r));
        expect(() => verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: badShardSha })).toThrow(
            'Lane shard-1 SHA mismatch',
        );

        expect(() => verifyReceipts({ allTests: plan.allTests, mainSha256: MAIN_SHA, receipts: [...base, base[0]!] })).toThrow(
            'Duplicate receipt for lane',
        );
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
                ['shard-1', 1],
                ['part-2', 2],
                ['shard-3', 3],
            ] as const) {
                writeFileSync(path.join(tmp, 'lanes', lane + '.txt'), names.map((name) => MAIN_BIN_ID + '::' + name).join('\n'));
                const output = execFileSync(process.execPath, [script, 'run', lane, tmp, tmp, '', path.join(tmp, lane + '.json')], {
                    encoding: 'utf8',
                    env: { ...process.env, AGENT_ENV_BOOKED: '1', RUST_TEST_THREADS: String(slots) },
                });
                const total = [...output.matchAll(/^slots (\d+)$/gmu)].reduce((sum, match) => sum + Number(match[1]), 0);
                expect(total).toBeLessThanOrEqual(slots);
                expect([...output.matchAll(/^case (.*)$/gmu)].map((match) => match[1]).sort()).toEqual([...names].sort());
            }
        } finally {
            rmSync(tmp, { recursive: true, force: true });
        }
    });

    it('runs end-to-end plan -> run -> verify with a real fake libtest executable', () => {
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
            const ghOut = path.join(tmp, 'gh.out');
            execFileSync(process.execPath, [script, 'plan', desktopDir, stageDir, ghOut, jsonFile]);

            const env = { ...process.env, RUNNER_TEMP: tmp };
            const runner = [script, 'cargo-runner'];
            execFileSync(process.execPath, [...runner, mainExe], { env, cwd: desktopDir });
            const parts = path.join(tmp, 'desktop-parts');
            execFileSync(process.execPath, [script, 'plan-main', parts, 'x86_64-unknown-linux-gnu', '3'], { cwd: desktopDir });
            expect(readFileSync(path.join(parts, 'plan', 'all.txt'), 'utf8')).toEqual(
                readFileSync(path.join(stageDir, 'plan', 'all.txt'), 'utf8'),
            );
            const partsMeta = JSON.parse(readFileSync(path.join(parts, 'plan', 'meta.json'), 'utf8')) as { lanes: string[] };
            expect(partsMeta.lanes).toEqual(['part-1', 'part-2', 'part-3']);
            // Other Cargo targets still execute and propagate failures.
            expect(() => execFileSync(process.execPath, [...runner, process.execPath, '-e', 'process.exit(1)'], { env })).toThrow();

            const partReceiptsDir = path.join(tmp, 'part-receipts');
            for (const lane of partsMeta.lanes) {
                const runDesktop = path.join(tmp, `run-parts-${lane}`, 'desktop');
                mkdirSync(runDesktop, { recursive: true });
                execFileSync(process.execPath, [
                    script,
                    'run',
                    lane,
                    path.join(parts, 'plan'),
                    runDesktop,
                    path.join(parts, 'program', 'desktop-tests'),
                    path.join(partReceiptsDir, `${lane}.json`),
                ]);
            }
            const mainSha = sha256File(mainExe);
            writeFileSync(
                path.join(partReceiptsDir, 'roundtrip.json'),
                JSON.stringify({ lane: ROUNDTRIP_LANE, mainSha256: mainSha, scenarios: 141, failedCount: 0 }),
            );
            const partsOut = execFileSync(process.execPath, [script, 'verify', path.join(parts, 'plan'), partReceiptsDir, mainSha], {
                encoding: 'utf8',
                env: { ...process.env, DESKTOP_PLATFORM: 'aarch64-apple-darwin' },
            });
            expect(partsOut).toContain('Desktop aarch64-apple-darwin Gate (8/8 tests exact-once, 1 ignored, 141 roundtrip');
            expect(readFileSync(ghOut, 'utf8')).toContain(`test_binary_sha256=${mainSha}`);

            const receiptsDir = path.join(tmp, 'receipts');
            const stagedFp = path.join(stageDir, 'plan', 'helpers', 'target/x86_64-unknown-linux-gnu/debug/examples/fake-provider');
            chmodSync(stagedFp, 0o644);
            for (const lane of TEST_LANES) {
                const runDesktop = path.join(tmp, `run-${lane}`, 'desktop');
                mkdirSync(runDesktop, { recursive: true });
                execFileSync(process.execPath, [
                    script,
                    'run',
                    lane,
                    path.join(stageDir, 'plan'),
                    runDesktop,
                    path.join(stageDir, 'program', 'desktop-tests'),
                    path.join(receiptsDir, `${lane}.json`),
                    mainSha,
                ]);
                const copiedFp = path.join(runDesktop, 'target/x86_64-unknown-linux-gnu/debug/examples/fake-provider');
                expect(statSync(copiedFp).mode & 0o111).not.toBe(0);
            }
            writeFileSync(
                path.join(receiptsDir, 'roundtrip.json'),
                JSON.stringify({ lane: ROUNDTRIP_LANE, mainSha256: mainSha, scenarios: 141, failedCount: 0 }),
            );

            const out = execFileSync(process.execPath, [script, 'verify', path.join(stageDir, 'plan'), receiptsDir, mainSha], {
                encoding: 'utf8',
            });
            expect(out).toContain('8/8 tests exact-once, 1 ignored, 141 roundtrip');
        } finally {
            rmSync(tmp, { recursive: true, force: true });
        }
    });
});
