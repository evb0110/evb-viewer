#!/usr/bin/env node
/** Deterministic sharding, single-build staging, exact-SHA execution, and fail-closed union check for desktop CI. */
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { hashCargoArtifact } from '../lib/hash-cargo-artifact.mjs';

export const ROUNDTRIP_LANE = 'roundtrip';
export const MAIN_BIN_ID = 'evb-desktop:bin:evb-viewer-next';
/** Linux times (ms) of the slowest tests, as the runs print them; a test program can name one for all its tests.
 * The others take DEFAULT_TEST_MS on average. */
const DEFAULT_TEST_MS = 180;
/** @type {Readonly<Record<string, number>>} */
const WEIGHTS_MS = Object.freeze({
    'evb-updater:test:macos_handoff': 3_800,
    'viewport::controls::view::chrome_layout_tests::settled_chrome_controls_fit': 34_700,
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one': 27_200,
    'store::installed::tests::a_store_whose_folder_or_owner_record_is_refused_does_not_stop_the_start': 16_000,
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place': 15_900,
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area': 15_500,
    'svg::tests::a_picture_inside_is_drawn_and_a_file_it_names_is_not_opened': 11_300,
    'viewport::scan::tests::scan_progress_throttles_repaints_skips_shared_reprojection_and_cancels_immediately': 10_300,
    'assistant::chat::tests::a_codex_error_without_a_completion_ends_its_turn_and_no_later_one': 10_200,
    'store::installed::tests::of_two_stores_the_one_that_cannot_be_read_does_not_stop_the_start': 10_000,
    'workspace::session::tests::recovery::quit_ends_the_app_beside_a_save_that_never_ends': 6_900,
    'selection::tests::untagged_and_very_long_tagged_pages_stay_fast_and_bounded': 6_500,
    'ui::sash::tests::all_real_edges_share_one_look_and_behaviour': 6_100,
    'print::raster::tests::a_marked_line_makes_only_its_own_strips_coloured': 6_100,
    'store::reach::tests::slow_work_on_a_drive_that_delivers_has_as_long_as_it_needs': 6_000,
    'pilot_edit::tests::a_recovery_that_goes_on_late_leaves_the_work_the_app_uses_now': 5_300,
    'viewport::scan::foot_tests::the_foot_keeps_its_place_in_every_state_language_and_size': 5_200,
    'svg::tests::a_small_picture_is_drawn_sharp_and_a_huge_one_within_the_limit': 5_100,
    'task_manager::tests::a_stuck_engine_leaves_the_version_unknown_and_the_numbers_alone': 5_100,
});

const ok = (/** @type {unknown} */ v, /** @type {string} */ m) => {
    if (!v) {
        throw new Error(m);
    }
};
const lines = (/** @type {string} */ p) => fs.readFileSync(p, 'utf8').split(/\r?\n/u).filter(Boolean);
const readJson = (/** @type {string} */ p) => JSON.parse(fs.readFileSync(p, 'utf8'));
const wr = (/** @type {string} */ p, /** @type {string} */ s) => {
    fs.mkdirSync(path.dirname(p), { recursive: true });
    fs.writeFileSync(p, s);
};
export const parseTestList = (/** @type {string} */ s) =>
    [...new Set(s.split(/\r?\n/u).flatMap((l) => (l.trim().endsWith(': test') ? [l.trim().slice(0, -6)] : [])))].sort();
const cpExec = (/** @type {string} */ s, /** @type {string} */ d) => {
    fs.mkdirSync(path.dirname(d), { recursive: true });
    fs.copyFileSync(s, d);
    fs.chmodSync(d, 0o755);
};
const cpTree = (/** @type {string} */ s, /** @type {string} */ d) => {
    if (fs.existsSync(s)) {
        for (const r of fs.readdirSync(s, { recursive: true }).map(String)) {
            if (fs.statSync(path.join(s, r)).isFile()) {
                cpExec(path.join(s, r), path.join(d, r));
            }
        }
    }
};

const weight = (/** @type {string} */ id) => {
    const at = id.indexOf('::');
    return WEIGHTS_MS[id.slice(at + 2)] ?? WEIGHTS_MS[id.slice(0, at)] ?? DEFAULT_TEST_MS;
};

/** Longest test first, each to the emptiest bucket.
 * @param {readonly string[]} ids @param {Array<{id: string, ms: number, items: string[]}>} buckets */
function deal(ids, buckets) {
    for (const id of [...ids].sort((a, b) => weight(b) - weight(a) || a.localeCompare(b))) {
        const target = buckets.reduce((least, bucket) => (bucket.ms < least.ms ? bucket : least));
        target.ms += weight(id);
        target.items.push(id);
    }
}

/** @param {Readonly<Record<string, readonly string[]>>} testsByBinary @param {{partCount?: number, roundtripWeightMs?: number}} [options] */
export function planShards(testsByBinary, options = {}) {
    const { partCount = 0, roundtripWeightMs = 200_000 } = options;
    ok(Number.isInteger(partCount) && partCount >= 2, `Invalid part count: ${partCount}`);
    const testLanes = Array.from({ length: partCount }, (_, i) => `part-${i + 1}`);
    const buckets = testLanes.map((id) => ({ id, ms: 0, items: /** @type {string[]} */ ([]) }));
    const allTests = Object.entries(testsByBinary)
        .flatMap(([binId, names]) => [...new Set(names)].map((name) => `${binId}::${name}`))
        .sort();
    const isMain = (/** @type {string} */ id) => id.startsWith(`${MAIN_BIN_ID}::`);
    // Only the first lane has the other test programs and the roundtrip.
    const first = buckets.slice(0, 1);
    deal(
        allTests.filter((id) => !isMain(id)),
        first,
    );
    const mainTests = allTests.filter(isMain);
    const share = mainTests.reduce((ms, id) => ms + weight(id), 0) / (partCount + 1);
    first.forEach((b) => (b.ms += Math.min(roundtripWeightMs, share)));
    deal(mainTests, buckets);
    buckets.forEach((b) => ok(b.items.length > 0, `Planned lane ${b.id} is empty`));
    return { allTests, lanes: Object.fromEntries(buckets.map((b) => [b.id, b.items.sort()])), testLanes };
}

/** @param {{allTests: readonly string[], mainSha256: string, receipts: ReadonlyArray<{lane: string, mainSha256: string, passed?: readonly string[], failed?: readonly string[], scenarios?: number, failedCount?: number, timing?: Record<string, number>}>, testLanes: readonly string[]}} input */
export function verifyReceipts({ allTests, mainSha256, receipts, testLanes }) {
    const byLane = new Map(receipts.map((r) => [r.lane, r]));
    ok(byLane.size === receipts.length, 'Duplicate receipt for lane');
    const allowed = new Set([...testLanes, ROUNDTRIP_LANE]);
    allowed.forEach((l) => ok(byLane.has(l), `Missing receipt for lane: ${l}`));
    byLane.forEach((_, l) => ok(allowed.has(l), `Unexpected receipt lane: ${l}`));
    /** @type {Map<string, string>} */
    const seen = new Map();
    /** @type {Record<string, number>} */
    const perLaneCounts = {};
    for (const lane of testLanes) {
        const r = /** @type {(typeof receipts)[number]} */ (byLane.get(lane));
        ok(r.mainSha256 === mainSha256, `Lane ${lane} SHA mismatch`);
        ok(Array.isArray(r.failed) && r.failed.length === 0 && (r.passed?.length ?? 0) > 0, `Lane ${lane} failed or ran zero tests`);
        perLaneCounts[lane] = r.passed?.length ?? 0;
        for (const id of r.passed ?? []) {
            ok(!seen.has(id), `Doubled test ${id} (${seen.get(id)}, ${lane})`);
            seen.set(id, lane);
        }
    }
    const exp = new Set(allTests);
    const missing = allTests.filter((id) => !seen.has(id));
    const extra = [...seen.keys()].filter((id) => !exp.has(id));
    ok(missing.length === 0, `Missing ${missing.length} test(s): ${missing.slice(0, 5).join(', ')}`);
    ok(extra.length === 0, `Unexpected ${extra.length} test(s): ${extra.slice(0, 5).join(', ')}`);
    const rt = /** @type {(typeof receipts)[number]} */ (byLane.get(ROUNDTRIP_LANE));
    ok(
        rt.mainSha256 === mainSha256 && Number.isInteger(rt.scenarios) && (rt.scenarios ?? 0) > 0 && rt.failedCount === 0,
        'Invalid roundtrip receipt or SHA',
    );
    return { total: allTests.length, uniquePassed: seen.size, mainSha256, perLaneCounts, roundtripScenarios: rt.scenarios ?? 0 };
}

/** @param {string} exe @param {readonly string[]} names @param {string} cwd @param {number} th @returns {Promise<string[]>} */
async function runLibtest(exe, names, cwd, th) {
    // CreateProcess limits the entire command line to 32,767 UTF-16 units.
    if (process.platform === 'win32' && names.join(' ').length > 24_000) {
        ok(names.length > 1, 'Test name exceeds the Windows command line limit');
        const mid = Math.floor(names.length / 2);
        return [...(await runLibtest(exe, names.slice(0, mid), cwd, th)), ...(await runLibtest(exe, names.slice(mid), cwd, th))].sort();
    }
    return new Promise((resolve, reject) => {
        const c = spawn(exe, ['--exact', `--test-threads=${th}`, ...names], {
            cwd,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        // Whole lines only, since several programs write here. A slow test shows its seconds, a stuck one its name.
        let [out, rest, since] = ['', '', Date.now()];
        /** @type {NodeJS.Timeout | undefined} */
        let stuck;
        c.stdout.on('data', (b) => {
            out += b;
            const seconds = (Date.now() - since) / 1000;
            const full = (rest + b).split('\n');
            rest = full.pop() ?? '';
            full.forEach((line, i) => process.stdout.write(`${line}${i === 0 && seconds >= 5 ? ` ${seconds.toFixed(1)}s` : ''}\n`));
            since = Date.now();
            clearTimeout(stuck);
            stuck = setTimeout(() => process.stdout.write(`${rest}has been running for over 60 seconds\n`), 60_000);
        });
        c.stderr.on('data', (b) => process.stderr.write(b));
        c.on('error', reject);
        c.on('close', (code, sig) => {
            clearTimeout(stuck);
            process.stdout.write(rest);
            const m = [...out.matchAll(/^test result:\s+ok\.\s+(\d+)\s+passed;\s+0\s+failed;\s+0\s+ignored;/gmu)].at(-1);
            return code !== 0 || sig || Number(m?.[1] ?? -1) !== names.length
                ? reject(new Error(`libtest failed (${m?.[1] ?? 0}/${names.length}, code=${code ?? sig})`))
                : resolve([...names].sort());
        });
    });
}

/** @param {string} exe @param {string} cwd @param {string[]} args */
function list(exe, cwd, ...args) {
    const r = spawnSync(exe, [...args, '--list', '--format', 'terse'], { cwd, encoding: 'utf8', maxBuffer: 64 << 20 });
    ok(r.status === 0, `Failed to list ${exe}`);
    return parseTestList(r.stdout);
}

/** One process per CPU takes the next batch, the longest first: one process alone would leave a long test for the end.
 * @param {string} exe @param {string} binId @param {readonly string[]} names @param {string} cwd */
async function runTests(exe, binId, names, cwd) {
    const booked = process.env.AGENT_ENV_BOOKED === '1' ? Number(process.env.RUST_TEST_THREADS) : 0;
    const cpus = Number.isSafeInteger(booked) && booked > 0 ? booked : Math.max(2, os.availableParallelism());
    const slots = Array.from({ length: binId === MAIN_BIN_ID ? cpus * 6 : 1 }, () => ({
        id: '',
        ms: 0,
        items: /** @type {string[]} */ ([]),
    }));
    const ids = names.map((name) => `${binId}::${name}`);
    deal(ids, slots);
    const bare = slots.map((slot) => slot.items.map((id) => id.slice(binId.length + 2))).filter((items) => items.length > 0);
    const workers = slots.length > 1 ? cpus : 1;
    /** @type {string[]} */
    const passed = [];
    const work = async () => {
        for (let next = bare.shift(); next; next = bare.shift()) {
            passed.push(...(await runLibtest(exe, next, cwd, cpus / workers)));
        }
    };
    await Promise.all(Array.from({ length: workers }, work));
    return passed;
}

const ELSEWHERE = '_in_another_part';

/** Runs the app's tests in the part of them that EVB_TESTS compiled, and names all of them for `verify-parts`.
 * @param {string[]} args */
async function cmdPart([receipt = '']) {
    const [exe, cwd] = [fs.readFileSync(path.join(process.env.RUNNER_TEMP ?? os.tmpdir(), 'desktop-parts', 'main'), 'utf8'), process.cwd()];
    const listed = list(exe, cwd);
    const skipped = new Set(list(exe, cwd, '--ignored'));
    // Every part has the helpers that tests start by name. The first one runs them.
    const own = listed.filter((n) => !n.endsWith(ELSEWHERE) && (!n.endsWith('_child') || process.env.EVB_TESTS?.startsWith('1-')));
    const [active, ignored] = [own.filter((n) => !skipped.has(n)), own.filter((n) => skipped.has(n))];
    const passed = await runTests(exe, MAIN_BIN_ID, active, cwd);
    wr(path.resolve(receipt), JSON.stringify({ all: listed.map((n) => n.replace(ELSEWHERE, '')).sort(), passed, ignored }));
}

/** @param {ReadonlyArray<{all: readonly string[], passed: readonly string[], ignored: readonly string[]}>} parts */
export function verifyParts(parts) {
    const all = parts[0]?.all ?? [];
    ok(all.length > 0 && parts.every((p) => p.passed.length > 0), 'A part ran no tests');
    const same = parts.every((p) => p.all.join() === all.join());
    ok(same, 'The parts do not name the same tests');
    const done = parts.flatMap((p) => [...p.passed, ...p.ignored]).sort();
    ok(done.join() === all.join(), `Not every test is in exactly one part (${done.length} of ${all.length})`);
    return `${all.length} tests, each in exactly one of ${parts.length} parts, ${parts.flatMap((p) => p.ignored).length} ignored`;
}

// Cargo still selects and runs every other target, including integration and
// doc tests. Only the large application test binary moves to separate runners.
/** @param {string[]} args */
function cargoRunner([exe = '', ...args]) {
    if (!/^evb_viewer_next-[a-f0-9]+(?:\.exe)?$/u.test(path.basename(exe))) {
        const result = spawnSync(exe, args, { stdio: 'inherit' });
        if (result.error) {
            throw result.error;
        }
        process.exitCode = result.status ?? 1;
        return;
    }
    ok(args.length === 0, 'Cannot shard a filtered application test run');
    const stage = path.join(process.env.RUNNER_TEMP ?? os.tmpdir(), 'desktop-parts');
    fs.mkdirSync(stage);
    fs.writeFileSync(path.join(stage, 'main'), path.resolve(exe));
}

/** @param {string[]} args */
function planMain([stage = '', target = '', partCountArg = '']) {
    const desktop = process.cwd();
    const exe = fs.readFileSync(path.join(stage, 'main'), 'utf8').trim();
    const helper = path.join(
        desktop,
        'target',
        target,
        'debug',
        'examples',
        process.platform === 'win32' ? 'fake-provider.exe' : 'fake-provider',
    );
    const bins = [
        { id: MAIN_BIN_ID, kind: 'bin', name: 'evb-viewer-next', abs: exe, test: true },
        { id: 'evb-desktop:example:fake-provider', kind: 'example', name: 'fake-provider', abs: helper, test: false },
    ].map((b) => ({ ...b, rel: path.relative(desktop, b.abs).replaceAll('\\', '/') }));
    return stageTests(desktop, stage, bins, { partCount: Number(partCountArg) });
}

/** @param {string[]} args */
function cmdPlan(args) {
    const [desktopArg = 'desktop', stageArg = '', ...jsonFiles] = args;
    const [desktopDir, stageDir] = [path.resolve(desktopArg), path.resolve(stageArg)];
    /** @type {Map<string, {id: string, kind: string, name: string, abs: string, rel: string, test: boolean}>} */
    const bins = new Map();
    for (const raw of jsonFiles.flatMap(lines).filter((l) => l.startsWith('{'))) {
        const m = JSON.parse(raw);
        const [name, kind, test] = [String(m?.target?.name ?? ''), String(m?.target?.kind?.[0] ?? 'bin'), m?.profile?.test === true];
        if (m?.reason === 'compiler-artifact' && typeof m.executable === 'string' && (test || kind === 'bin' || kind === 'example')) {
            const pkg = (String(m.package_id ?? '').split('#')[1] ?? String(m.package_id ?? '')).split(/[@\s]/u)[0] ?? name;
            const abs = path.resolve(m.executable);
            const rel = path.relative(desktopDir, abs).replaceAll('\\', '/');
            bins.set(`${test}:${pkg}:${kind}:${name}`, { id: `${pkg}:${kind}:${name}`, kind, name, abs, rel, test });
        }
    }
    // The roundtrip is not in these parts.
    return stageTests(desktopDir, stageDir, [...bins.values()], { partCount: Number(process.env.PARTS), roundtripWeightMs: 0 });
}

/** @param {string} desktopDir @param {string} stageDir
 * @param {Array<{id: string, kind: string, name: string, abs: string, rel: string, test: boolean}>} bins
 * @param {{partCount?: number, roundtripWeightMs?: number}} options */
async function stageTests(desktopDir, stageDir, bins, options) {
    /** @type {Record<string, string[]>} */
    const testsByBinary = {};
    let totalIgnored = 0;
    const vals = bins.sort((x, y) => x.id.localeCompare(y.id));
    const binaries = [];
    for (const b of vals.filter((entry) => entry.test)) {
        const ign = new Set(list(b.abs, desktopDir, '--ignored'));
        totalIgnored += ign.size;
        testsByBinary[b.id] = list(b.abs, desktopDir).filter((n) => !ign.has(n));
        const { sha256 } = await hashCargoArtifact(b.abs);
        binaries.push({ id: b.id, relPath: b.rel, sha256 });
    }
    const mainBin = binaries.find((b) => b.id === MAIN_BIN_ID);
    const fp = vals.find((h) => !h.test && h.kind === 'example' && h.name === 'fake-provider');
    ok(mainBin && fp, `Missing ${MAIN_BIN_ID} or fake-provider`);
    const { allTests, lanes, testLanes } = planShards(testsByBinary, options);
    const active = binaries.filter((b) => (testsByBinary[b.id]?.length ?? 0) > 0);
    const extras = [
        ...active.filter((b) => b.id !== MAIN_BIN_ID).map((b) => b.relPath),
        ...vals.filter((h) => !h.test && h !== fp).map((h) => h.rel),
    ];
    const planDir = path.join(stageDir, 'plan');
    wr(path.join(planDir, 'all.txt'), `${allTests.join('\n')}\n`);
    wr(
        path.join(planDir, 'meta.json'),
        `${JSON.stringify({ mainRelPath: mainBin?.relPath, mainSha256: mainBin?.sha256, totalIgnored, lanes: testLanes, binaries: active })}\n`,
    );
    testLanes.forEach((l) => wr(path.join(planDir, 'lanes', `${l}.txt`), `${(lanes[l] ?? []).join('\n')}\n`));
    cpExec(path.join(desktopDir, String(mainBin?.relPath)), path.join(stageDir, 'program', 'desktop-tests'));
    cpExec(path.join(desktopDir, String(fp?.rel)), path.join(planDir, 'helpers', String(fp?.rel)));
    extras.forEach((rel) => cpExec(path.join(desktopDir, rel), path.join(stageDir, 'extras', rel)));
    process.stdout.write(
        `Planned ${allTests.length} across ${testLanes.length} lanes (${totalIgnored} ignored) sha256=${mainBin?.sha256.slice(0, 12)}\n`,
    );
}

/** @param {string[]} args */
async function cmdRun(args) {
    const [lane = '', planArg = '', desktopArg = 'desktop', programArg = '', receiptArg = '', extrasArg = ''] = args;
    const [desktopDir, planDir] = [path.resolve(desktopArg), path.resolve(planArg)];
    /** @type {{mainRelPath: string, mainSha256: string, binaries: Array<{id: string, relPath: string, sha256: string}>}} */
    const meta = readJson(path.join(planDir, 'meta.json'));
    if (programArg) {
        cpExec(path.resolve(programArg), path.join(desktopDir, meta.mainRelPath));
        cpTree(path.join(planDir, 'helpers'), desktopDir);
    }
    if (extrasArg) {
        cpTree(path.resolve(extrasArg), desktopDir);
    }
    const binById = new Map(meta.binaries.map((b) => [b.id, b]));
    /** @type {Map<string, string[]>} */
    const byBin = new Map();
    for (const q of lines(path.join(planDir, 'lanes', `${lane}.txt`))) {
        const i = q.indexOf('::');
        const k = q.slice(0, i);
        (byBin.get(k) ?? byBin.set(k, []).get(k))?.push(q.slice(i + 2));
    }
    const t0 = Date.now();
    /** @type {string[]} */
    const passed = [];
    for (const [binId, names] of [...byBin.entries()].sort(([x], [y]) => x.localeCompare(y))) {
        const bin = binById.get(binId);
        ok(bin, `Unknown binary ${binId}`);
        const exe = path.join(desktopDir, String(bin?.relPath));
        fs.chmodSync(exe, 0o755);
        ok((await hashCargoArtifact(exe)).sha256 === bin?.sha256, `SHA mismatch for ${binId}`);
        (await runTests(exe, binId, names, desktopDir)).forEach((n) => passed.push(`${binId}::${n}`));
    }
    const timing = {
        setupSeconds: Number(process.env.SETUP_S || 0),
        downloadSeconds: Number(process.env.DOWNLOAD_S || 0),
        compileSeconds: 0,
        runSeconds: Number(((Date.now() - t0) / 1000).toFixed(2)),
    };
    wr(path.resolve(receiptArg), `${JSON.stringify({ lane, mainSha256: meta.mainSha256, passed: passed.sort(), failed: [], timing })}\n`);
    process.stdout.write(
        `TIMING lane=${lane} setup=${timing.setupSeconds}s download=${timing.downloadSeconds}s compile=0s run=${timing.runSeconds}s tests=${passed.length} sha256=${meta.mainSha256.slice(0, 12)}\n`,
    );
}

/** @param {string[]} args */
function cmdVerify(args) {
    const [planArg = '', receiptsArg = ''] = args;
    const planDir = path.resolve(planArg);
    const meta = readJson(path.join(planDir, 'meta.json'));
    const rDir = path.resolve(receiptsArg);
    const receipts = fs
        .readdirSync(rDir, { recursive: true })
        .map((r) => path.join(rDir, String(r)))
        .filter((f) => f.endsWith('.json'))
        .map(readJson);
    const testLanes = meta.lanes;
    const s = verifyReceipts({ allTests: lines(path.join(planDir, 'all.txt')), mainSha256: meta.mainSha256, receipts, testLanes });
    const rows = [...testLanes, ROUNDTRIP_LANE].map((l) => {
        const t = receipts.find((x) => x.lane === l)?.timing ?? {};
        return `| ${l} | ${l === ROUNDTRIP_LANE ? s.roundtripScenarios : s.perLaneCounts[l]} | ${t.setupSeconds ?? 0}s | ${t.downloadSeconds ?? 0}s | ${t.compileSeconds ?? 0}s | ${t.runSeconds ?? 0}s |`;
    });
    const out = [
        `## Desktop ${process.env.DESKTOP_PLATFORM} Gate (${s.uniquePassed}/${s.total} tests exact-once, ${meta.totalIgnored} ignored, ${s.roundtripScenarios} roundtrip, sha256=${s.mainSha256.slice(0, 12)})`,
        '| Lane | Count | Setup | Transfer | Compile | Run |',
        '|---|---:|---:|---:|---:|---:|',
        ...rows,
    ].join('\n');
    process.stdout.write(`${out}\n`);
    if (process.env.GITHUB_STEP_SUMMARY) {
        fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `\n${out}\n`);
    }
}

if (process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const [cmd, ...rest] = process.argv.slice(2);
    /** @type {Record<string, (a: string[]) => unknown>} */
    const fns = {
        plan: cmdPlan,
        run: cmdRun,
        verify: cmdVerify,
        part: cmdPart,
        'verify-parts': (files) => process.stdout.write(`${verifyParts(files.map(readJson))}\n`),
        'cargo-runner': cargoRunner,
        'plan-main': planMain,
    };
    const run = fns[cmd ?? ''] ?? (() => ok(false, `Usage: ${Object.keys(fns).join(' | ')}`));
    Promise.resolve(run(rest)).catch((e) => {
        process.stderr.write(`${e instanceof Error ? e.message : String(e)}\n`);
        process.exitCode = 1;
    });
}
