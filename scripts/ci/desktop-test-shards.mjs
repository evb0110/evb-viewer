#!/usr/bin/env node
/** Deterministic sharding, single-build staging, exact-SHA execution, and fail-closed union check for desktop CI. */
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export const NORMAL_SHARDS = Object.freeze(['shard-1', 'shard-2', 'shard-3', 'shard-4']);
export const LAYOUT_LANE = 'layout';
export const TEST_LANES = Object.freeze([...NORMAL_SHARDS, LAYOUT_LANE]);
export const ROUNDTRIP_LANE = 'roundtrip';
export const MAIN_BIN_ID = 'evb-desktop:bin:evb-viewer-next';
export const LAYOUT_TESTS = Object.freeze([
    'workspace::window::first_frame::the_first_frame_after_a_change_is_the_settled_one',
    'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area',
]);
export const EARLY_START_TESTS = Object.freeze([
    'workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back',
    'workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place',
]);
/** @type {Readonly<Record<string, number>>} */
const WEIGHTS_MS = Object.freeze({
    [`${MAIN_BIN_ID}::${EARLY_START_TESTS[0]}`]: 55_000,
    [`${MAIN_BIN_ID}::${EARLY_START_TESTS[1]}`]: 50_000,
    [`${MAIN_BIN_ID}::viewport::controls`]: 55_000,
    [`${MAIN_BIN_ID}::store::installed`]: 48_000,
    [`${MAIN_BIN_ID}::workspace::window`]: 42_000,
    [`${MAIN_BIN_ID}::viewport::editor`]: 40_000,
    [`${MAIN_BIN_ID}::viewport::input`]: 38_000,
    [`${MAIN_BIN_ID}::viewport::scan`]: 35_000,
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
export const sha256File = (/** @type {string} */ p) => createHash('sha256').update(fs.readFileSync(p)).digest('hex');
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

/** @param {Readonly<Record<string, readonly string[]>>} testsByBinary */
export function planShards(testsByBinary) {
    const main = new Set(testsByBinary[MAIN_BIN_ID] ?? []);
    ok(
        LAYOUT_TESTS.every((n) => main.has(n)),
        'Missing required layout matrix test',
    );
    /** @type {string[]} */
    const allTests = [];
    /** @type {Record<string, string[]>} */
    const groups = {};
    const shards = NORMAL_SHARDS.map((id) => ({ id, ms: 0, items: /** @type {string[]} */ ([]) }));
    const s1 = /** @type {(typeof shards)[number]} */ (shards[0]);
    const wt = (/** @type {string} */ k, /** @type {number} */ n) => WEIGHTS_MS[k] ?? (k.includes('#') ? 11_250 : Math.max(100, n * 120));
    for (const binId of Object.keys(testsByBinary).sort()) {
        const list = [...new Set(testsByBinary[binId] ?? [])].sort();
        list.forEach((n) => allTests.push(`${binId}::${n}`));
        if (binId !== MAIN_BIN_ID) {
            s1.ms += list.length > 0 && s1.ms === 0 ? 18_000 : 0;
            s1.items.push(...list.map((n) => `${binId}::${n}`));
            continue;
        }
        list.filter((n) => !LAYOUT_TESTS.includes(n)).forEach((name, i) => {
            const full = `${binId}::${name}`;
            const p = name.split('::');
            const p2 = `${p[0]}::${p[1] ?? ''}`;
            const sKey = p.length >= 5 ? `${binId}::${p.slice(0, 4).join('::')}` : `${binId}::session#${i % 4}`;
            const k = WEIGHTS_MS[full] !== undefined ? full : p2 === 'workspace::session' && p[2] === 'tests' ? sKey : `${binId}::${p2}`;
            (groups[k] ??= []).push(full);
        });
    }
    for (const g of Object.entries(groups)
        .map(([k, items]) => ({ k, items: items.sort(), ms: wt(k, items.length) }))
        .sort((a, b) => b.ms - a.ms || a.k.localeCompare(b.k))) {
        const t = /** @type {(typeof shards)[number]} */ ([...shards].sort((a, b) => a.ms - b.ms || a.id.localeCompare(b.id))[0]);
        t.ms += g.ms;
        t.items.push(...g.items);
    }
    /** @type {Record<string, string[]>} */
    const lanes = { [LAYOUT_LANE]: LAYOUT_TESTS.map((n) => `${MAIN_BIN_ID}::${n}`).sort() };
    for (const s of shards) {
        ok(s.items.length > 0, `Planned lane ${s.id} is empty`);
        lanes[s.id] = s.items.sort();
    }
    return { allTests: allTests.sort(), lanes };
}

/** @param {{allTests: readonly string[], mainSha256: string, receipts: ReadonlyArray<{lane: string, mainSha256: string, passed?: readonly string[], failed?: readonly string[], scenarios?: number, failedCount?: number, timing?: Record<string, number>}>, expectedMainSha256?: string}} input */
export function verifyReceipts({ allTests, mainSha256, receipts, expectedMainSha256 }) {
    ok(!expectedMainSha256 || mainSha256 === expectedMainSha256, 'Main binary SHA mismatch');
    const byLane = new Map(receipts.map((r) => [r.lane, r]));
    ok(byLane.size === receipts.length, 'Duplicate receipt for lane');
    const allowed = new Set([...TEST_LANES, ROUNDTRIP_LANE]);
    allowed.forEach((l) => ok(byLane.has(l), `Missing receipt for lane: ${l}`));
    byLane.forEach((_, l) => ok(allowed.has(l), `Unexpected receipt lane: ${l}`));
    /** @type {Map<string, string>} */
    const seen = new Map();
    /** @type {Record<string, number>} */
    const perLaneCounts = {};
    for (const lane of TEST_LANES) {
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

/** @param {string} exe @param {readonly string[]} names @param {string} cwd @param {number | undefined} th @returns {Promise<string[]>} */
async function runLibtest(exe, names, cwd, th) {
    // CreateProcess limits the entire command line to 32,767 UTF-16 units.
    if (process.platform === 'win32' && names.join(' ').length > 24000) {
        ok(names.length > 1, 'Test name exceeds the Windows command line limit');
        const mid = Math.floor(names.length / 2);
        return [...(await runLibtest(exe, names.slice(0, mid), cwd, th)), ...(await runLibtest(exe, names.slice(mid), cwd, th))];
    }
    return new Promise((resolve, reject) => {
        const c = spawn(exe, ['--exact', ...(th ? [`--test-threads=${th}`] : []), ...names], {
            cwd,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        let out = '';
        c.stdout.on('data', (b) => {
            out += b.toString('utf8');
            process.stdout.write(b);
        });
        c.stderr.on('data', (b) => process.stderr.write(b));
        c.on('error', reject);
        c.on('close', (code, sig) => {
            const m = [...out.matchAll(/^test result:\s+ok\.\s+(\d+)\s+passed;\s+0\s+failed;\s+0\s+ignored;/gmu)].at(-1);
            return code !== 0 || sig || Number(m?.[1] ?? -1) !== names.length
                ? reject(new Error(`libtest failed (${m?.[1] ?? 0}/${names.length}, code=${code ?? sig})`))
                : resolve([...names].sort());
        });
    });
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
function planMain([stage = '', target = '']) {
    const desktop = process.cwd();
    const exe = fs.readFileSync(path.join(stage, 'main'), 'utf8');
    const helper = path.join(
        desktop,
        'target',
        target,
        'debug',
        'examples',
        process.platform === 'win32' ? 'fake-provider.exe' : 'fake-provider',
    );
    const entries = [
        { id: MAIN_BIN_ID, kind: 'bin', name: 'evb-viewer-next', abs: exe, test: true },
        { id: 'evb-desktop:example:fake-provider', kind: 'example', name: 'fake-provider', abs: helper, test: false },
    ];
    stageTests(
        desktop,
        stage,
        '',
        entries.map((b) => ({ ...b, rel: path.relative(desktop, b.abs).replaceAll('\\', '/') })),
    );
}

/** @param {string[]} args */
function cmdPlan(args) {
    const [desktopArg = 'desktop', stageArg = '', ghOut = '', ...jsonFiles] = args;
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
    stageTests(desktopDir, stageDir, ghOut, [...bins.values()]);
}

/** @param {string} desktopDir @param {string} stageDir @param {string} ghOut
 * @param {Array<{id: string, kind: string, name: string, abs: string, rel: string, test: boolean}>} bins */
function stageTests(desktopDir, stageDir, ghOut, bins) {
    /** @type {Record<string, string[]>} */
    const testsByBinary = {};
    let totalIgnored = 0;
    const list = (/** @type {string} */ exe, /** @type {string[]} */ ex) => {
        const r = spawnSync(exe, [...ex, '--list', '--format', 'terse'], { cwd: desktopDir, encoding: 'utf8', maxBuffer: 64 << 20 });
        ok(r.status === 0, `Failed to list ${exe}`);
        return parseTestList(r.stdout);
    };
    const vals = bins.sort((x, y) => x.id.localeCompare(y.id));
    const binaries = vals
        .filter((b) => b.test)
        .map((b) => {
            const ign = new Set(list(b.abs, ['--ignored']));
            totalIgnored += ign.size;
            testsByBinary[b.id] = list(b.abs, []).filter((n) => !ign.has(n));
            return { id: b.id, relPath: b.rel, sha256: sha256File(b.abs) };
        });
    const mainBin = binaries.find((b) => b.id === MAIN_BIN_ID);
    const fp = vals.find((h) => !h.test && h.kind === 'example' && h.name === 'fake-provider');
    ok(mainBin && fp, `Missing ${MAIN_BIN_ID} or fake-provider`);
    const { allTests, lanes } = planShards(testsByBinary);
    const active = binaries.filter((b) => (testsByBinary[b.id]?.length ?? 0) > 0);
    const extras = [
        ...active.filter((b) => b.id !== MAIN_BIN_ID).map((b) => b.relPath),
        ...vals.filter((h) => !h.test && h !== fp).map((h) => h.rel),
    ];
    const planDir = path.join(stageDir, 'plan');
    wr(path.join(planDir, 'all.txt'), `${allTests.join('\n')}\n`);
    wr(
        path.join(planDir, 'meta.json'),
        `${JSON.stringify({ mainRelPath: mainBin?.relPath, mainSha256: mainBin?.sha256, totalIgnored, binaries: active })}\n`,
    );
    TEST_LANES.forEach((l) => wr(path.join(planDir, 'lanes', `${l}.txt`), `${(lanes[l] ?? []).join('\n')}\n`));
    cpExec(path.join(desktopDir, String(mainBin?.relPath)), path.join(stageDir, 'program', 'desktop-tests'));
    cpExec(path.join(desktopDir, String(fp?.rel)), path.join(planDir, 'helpers', String(fp?.rel)));
    extras.forEach((rel) => cpExec(path.join(desktopDir, rel), path.join(stageDir, 'extras', rel)));
    if (ghOut) {
        fs.appendFileSync(ghOut, `test_binary_sha256=${mainBin?.sha256}\nhas_extras=${extras.length > 0}\n`);
    }
    process.stdout.write(`Planned ${allTests.length} (${totalIgnored} ignored) sha256=${mainBin?.sha256.slice(0, 12)}\n`);
}

/** @param {string[]} args */
async function cmdRun(args) {
    const [lane = '', planArg = '', desktopArg = 'desktop', programArg = '', receiptArg = '', expectedSha = '', extrasArg = ''] = args;
    const [desktopDir, planDir] = [path.resolve(desktopArg), path.resolve(planArg)];
    /** @type {{mainRelPath: string, mainSha256: string, binaries: Array<{id: string, relPath: string, sha256: string}>}} */
    const meta = readJson(path.join(planDir, 'meta.json'));
    ok(!expectedSha || meta.mainSha256 === expectedSha, 'Main binary SHA mismatch');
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
    const cpus = Math.max(2, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
    const t0 = Date.now();
    /** @type {string[]} */
    const passed = [];
    for (const [binId, names] of [...byBin.entries()].sort(([x], [y]) => x.localeCompare(y))) {
        const bin = binById.get(binId);
        ok(bin, `Unknown binary ${binId}`);
        const exe = path.join(desktopDir, String(bin?.relPath));
        fs.chmodSync(exe, 0o755);
        ok(sha256File(exe) === bin?.sha256, `SHA mismatch for ${binId}`);
        const early = binId === MAIN_BIN_ID ? names.filter((n) => EARLY_START_TESTS.includes(n)) : [];
        const rest = names.filter((n) => !early.includes(n));
        const th = early.length > 0 ? Math.max(1, cpus - early.length) : undefined;
        const runs = [
            ...early.map((n) => runLibtest(exe, [n], desktopDir, 1)),
            ...(rest.length > 0 ? [runLibtest(exe, rest, desktopDir, th)] : []),
        ];
        (await Promise.all(runs)).flat().forEach((n) => passed.push(`${binId}::${n}`));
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
    const [planArg = '', receiptsArg = '', expectedMainSha256 = ''] = args;
    const planDir = path.resolve(planArg);
    const meta = readJson(path.join(planDir, 'meta.json'));
    const rDir = path.resolve(receiptsArg);
    const receipts = fs
        .readdirSync(rDir, { recursive: true })
        .map((r) => path.join(rDir, String(r)))
        .filter((f) => f.endsWith('.json'))
        .map(readJson);
    const s = verifyReceipts({
        allTests: lines(path.join(planDir, 'all.txt')),
        mainSha256: meta.mainSha256,
        receipts,
        ...(expectedMainSha256 ? { expectedMainSha256 } : {}),
    });
    const rows = [...TEST_LANES, ROUNDTRIP_LANE].map((l) => {
        const t = receipts.find((x) => x.lane === l)?.timing ?? {};
        return `| ${l} | ${l === ROUNDTRIP_LANE ? s.roundtripScenarios : s.perLaneCounts[l]} | ${t.setupSeconds ?? 0}s | ${t.downloadSeconds ?? 0}s | ${t.compileSeconds ?? 0}s | ${t.runSeconds ?? 0}s |`;
    });
    const out = [
        `## Desktop ${process.env.DESKTOP_PLATFORM ?? 'Linux'} Gate (${s.uniquePassed}/${s.total} tests exact-once, ${meta.totalIgnored} ignored, ${s.roundtripScenarios} roundtrip, sha256=${s.mainSha256.slice(0, 12)})`,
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
    const fns = { plan: cmdPlan, run: cmdRun, verify: cmdVerify, 'cargo-runner': cargoRunner, 'plan-main': planMain };
    Promise.resolve(fns[cmd ?? ''] ? fns[cmd ?? '']?.(rest) : ok(false, 'Usage: plan | run | verify')).catch((e) => {
        process.stderr.write(`${e instanceof Error ? e.message : String(e)}\n`);
        process.exitCode = 1;
    });
}
