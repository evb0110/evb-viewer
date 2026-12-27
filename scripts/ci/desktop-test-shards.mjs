#!/usr/bin/env node
/** Single-build sharding, exact-SHA execution, and fail-closed union check for Linux desktop CI. */
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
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
/** @type {readonly string[]} */
export const SOLO_TESTS = Object.freeze([]);
/** @type {Readonly<Record<string, number>>} */
const WEIGHTS_MS = Object.freeze({
    [`${MAIN_BIN_ID}::workspace::window::same_place::a_split_shows_the_same_place_twice_and_joining_brings_it_back`]: 55_000,
    [`${MAIN_BIN_ID}::workspace::window::same_place::closing_a_pane_and_moving_a_divider_keep_the_place`]: 50_000,
    [`${MAIN_BIN_ID}::workspace::session::tests`]: 45_000,
    [`${MAIN_BIN_ID}::workspace::session::tests::recovery`]: 28_000,
    [`${MAIN_BIN_ID}::store::installed`]: 48_000,
    [`${MAIN_BIN_ID}::viewport::input`]: 30_000,
    [`${MAIN_BIN_ID}::viewport::editor`]: 25_000,
    'evb-updater:test:selector': 17_000,
    'evb-desktop:lib:evb-desktop': 9_000,
});

/** @param {unknown} ok @param {string} msg */
const check = (ok, msg) => {
    if (!ok) {
        throw new Error(msg);
    }
};
/** @param {string} p */
export const sha256File = (p) => createHash('sha256').update(readFileSync(p)).digest('hex');
/** @param {string} out */
export const parseTestList = (out) =>
    [
        ...new Set(
            out
                .split(/\r?\n/u)
                .map((l) => l.trim())
                .filter((l) => l.endsWith(': test'))
                .map((l) => l.slice(0, -6)),
        ),
    ].sort();

/** @param {Readonly<Record<string, readonly string[]>>} testsByBinary */
export function planShards(testsByBinary) {
    const mainSet = new Set(testsByBinary[MAIN_BIN_ID] ?? []);
    check(
        LAYOUT_TESTS.every((n) => mainSet.has(n)),
        'Missing required layout matrix test',
    );
    /** @type {string[]} */
    const allTests = [];
    /** @type {Record<string, string[]>} */
    const groups = {};
    const shards = NORMAL_SHARDS.map((id) => ({ id, ms: 0, early: 0, items: /** @type {string[]} */ ([]) }));
    const shard1 = /** @type {(typeof shards)[number]} */ (shards[0]);
    /** @param {string} k @param {number} n */
    const weight = (k, n) =>
        WEIGHTS_MS[k] ?? (k.includes('#b') ? Math.round((WEIGHTS_MS[k.slice(0, k.indexOf('#b'))] ?? 0) / 4) : Math.max(100, n * 120));

    for (const binId of Object.keys(testsByBinary).sort()) {
        const runnable = [...new Set(testsByBinary[binId] ?? [])].sort();
        runnable.forEach((n) => allTests.push(`${binId}::${n}`));
        if (binId !== MAIN_BIN_ID) {
            shard1.ms += weight(binId, runnable.length);
            runnable.forEach((n) => shard1.items.push(`${binId}::${n}`));
            continue;
        }
        for (const name of runnable.filter((n) => !LAYOUT_TESTS.includes(n))) {
            const full = `${binId}::${name}`;
            const p = name.split('::');
            const p2 = p.slice(0, 2).join('::');
            const key =
                WEIGHTS_MS[full] !== undefined
                    ? full
                    : p2 === 'workspace::session' && p[2] === 'tests'
                      ? p.length >= 5
                          ? `${binId}::${p.slice(0, 4).join('::')}`
                          : `${binId}::workspace::session::tests#b${(createHash('sha256').update(name).digest()[0] ?? 0) % 4}`
                      : `${binId}::${p2}`;
            (groups[key] ??= []).push(full);
        }
    }
    const sorted = Object.entries(groups)
        .map(([key, items]) => ({
            key,
            items: items.sort(),
            ms: weight(key, items.length),
            early: items.length === 1 && EARLY_START_TESTS.includes((items[0] ?? '').slice(MAIN_BIN_ID.length + 2)),
        }))
        .sort((a, b) => Number(b.early) - Number(a.early) || b.ms - a.ms || a.key.localeCompare(b.key));
    for (const g of sorted) {
        const target = /** @type {(typeof shards)[number]} */ (
            [...shards].sort((a, b) => (g.early ? a.early - b.early : 0) || a.ms - b.ms || a.id.localeCompare(b.id))[0]
        );
        target.ms += g.ms;
        target.early += Number(g.early);
        target.items.push(...g.items);
    }
    /** @type {Record<string, string[]>} */
    const lanes = { [LAYOUT_LANE]: LAYOUT_TESTS.map((n) => `${MAIN_BIN_ID}::${n}`).sort() };
    for (const s of shards) {
        check(s.items.length > 0, `Planned lane ${s.id} is empty`);
        lanes[s.id] = s.items.sort();
    }
    return { allTests: allTests.sort(), lanes, estimatedMs: Object.fromEntries(shards.map((s) => [s.id, s.ms])) };
}

/** @param {{allTests: readonly string[], mainSha256: string, receipts: ReadonlyArray<{lane: string, mainSha256: string, passed?: readonly string[], failed?: readonly string[], scenarios?: number, failedCount?: number, timing?: Record<string, number>}>, expectedMainSha256?: string}} input */
export function verifyReceipts({ allTests, mainSha256, receipts, expectedMainSha256 }) {
    check(!expectedMainSha256 || mainSha256 === expectedMainSha256, 'Main binary SHA mismatch');
    /** @type {Map<string, (typeof receipts)[number]>} */
    const byLane = new Map();
    for (const r of receipts) {
        check(!byLane.has(r.lane), `Duplicate receipt for lane: ${r.lane}`);
        byLane.set(r.lane, r);
    }
    const allowed = new Set([...TEST_LANES, ROUNDTRIP_LANE]);
    allowed.forEach((lane) => check(byLane.has(lane), `Missing receipt for lane: ${lane}`));
    byLane.forEach((_, lane) => check(allowed.has(lane), `Unexpected receipt lane: ${lane}`));
    /** @type {Map<string, string>} */
    const seen = new Map();
    /** @type {Record<string, number>} */
    const perLaneCounts = {};
    for (const lane of TEST_LANES) {
        const r = /** @type {(typeof receipts)[number]} */ (byLane.get(lane));
        check(r.mainSha256 === mainSha256, `Lane ${lane} SHA mismatch`);
        check(
            Array.isArray(r.failed) && r.failed.length === 0 && Array.isArray(r.passed) && r.passed.length > 0,
            `Lane ${lane} failed or ran zero tests`,
        );
        perLaneCounts[lane] = r.passed?.length ?? 0;
        for (const id of r.passed ?? []) {
            check(!seen.has(id), `Doubled test ${id} (${seen.get(id)}, ${lane})`);
            seen.set(id, lane);
        }
    }
    const expected = new Set(allTests);
    const missing = allTests.filter((id) => !seen.has(id));
    const extra = [...seen.keys()].filter((id) => !expected.has(id));
    check(missing.length === 0, `Missing ${missing.length} test(s): ${missing.slice(0, 5).join(', ')}`);
    check(extra.length === 0, `Unexpected ${extra.length} test(s): ${extra.slice(0, 5).join(', ')}`);
    const rt = /** @type {(typeof receipts)[number]} */ (byLane.get(ROUNDTRIP_LANE));
    check(rt.mainSha256 === mainSha256, 'Roundtrip SHA mismatch');
    check(Number.isInteger(rt.scenarios) && (rt.scenarios ?? 0) > 0 && rt.failedCount === 0, 'Invalid roundtrip receipt');
    return { total: allTests.length, uniquePassed: seen.size, mainSha256, perLaneCounts, roundtripScenarios: rt.scenarios ?? 0 };
}

/** @param {string} src @param {string} dst */
const copyExec = (src, dst) => {
    mkdirSync(path.dirname(dst), { recursive: true });
    copyFileSync(src, dst);
    chmodSync(dst, 0o755);
};
/** @param {string} exe @param {readonly string[]} names @param {string} cwd @param {number | undefined} threads @returns {Promise<string[]>} */
const runLibtest = (exe, names, cwd, threads) =>
    new Promise((resolve, reject) => {
        const child = spawn(exe, ['--exact', ...(threads ? [`--test-threads=${threads}`] : []), ...names], {
            cwd,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        let out = '';
        child.stdout.on('data', (c) => {
            const t = c.toString('utf8');
            out += t;
            process.stdout.write(t);
        });
        child.stderr.on('data', (c) => process.stderr.write(c));
        child.on('error', reject);
        child.on('close', (code, signal) => {
            const m = /^test result:\s+ok\.\s+(\d+)\s+passed;\s+0\s+failed;\s+0\s+ignored;/mu.exec(out);
            return code !== 0 || signal || Number(m?.[1] ?? -1) !== names.length
                ? reject(new Error(`libtest failed (${m?.[1] ?? 0}/${names.length}, code=${code ?? signal})`))
                : resolve([...names].sort());
        });
    });

/** @param {string[]} argv */
async function main(argv) {
    const [cmd, ...a] = argv;
    if (cmd === 'plan') {
        const [desktopArg = 'desktop', stageArg = '', ghOut = '', ...jsonFiles] = a;
        const desktopDir = path.resolve(desktopArg);
        const stageDir = path.resolve(stageArg);
        /** @type {Map<string, {id: string, kind: string, name: string, abs: string, rel: string}>} */
        const testBins = new Map();
        /** @type {Map<string, {id: string, kind: string, name: string, abs: string, rel: string}>} */
        const helperBins = new Map();
        for (const raw of jsonFiles.flatMap((f) => readFileSync(f, 'utf8').split(/\r?\n/u)).filter((l) => l.startsWith('{'))) {
            const m = JSON.parse(raw);
            if (m?.reason !== 'compiler-artifact' || typeof m.executable !== 'string') {
                continue;
            }
            const name = String(m.target?.name ?? '');
            const kind = String(m.target?.kind?.[0] ?? 'bin');
            const p = String(m.package_id ?? '');
            const pkg = p.includes('#') ? (p.slice(p.indexOf('#') + 1).split('@')[0] ?? name) : (p.split(/\s+/u)[0] ?? name);
            const abs = path.resolve(m.executable);
            const rec = { id: `${pkg}:${kind}:${name}`, kind, name, abs, rel: path.relative(desktopDir, abs).replaceAll('\\', '/') };
            if (m.profile?.test === true) {
                testBins.set(rec.id, rec);
            } else if (kind === 'bin' || kind === 'example') {
                helperBins.set(rec.id, rec);
            }
        }
        /** @type {Record<string, string[]>} */
        const testsByBinary = {};
        let totalIgnored = 0;
        const binaries = [...testBins.values()]
            .sort((x, y) => x.id.localeCompare(y.id))
            .map((b) => {
                const all = spawnSync(b.abs, ['--list', '--format', 'terse'], {
                    cwd: desktopDir,
                    encoding: 'utf8',
                    maxBuffer: 64 * 1024 * 1024,
                });
                const ign = spawnSync(b.abs, ['--ignored', '--list', '--format', 'terse'], {
                    cwd: desktopDir,
                    encoding: 'utf8',
                    maxBuffer: 64 * 1024 * 1024,
                });
                check(all.status === 0 && ign.status === 0, `Failed to list ${b.id}`);
                const ignored = new Set(parseTestList(ign.stdout));
                totalIgnored += ignored.size;
                testsByBinary[b.id] = parseTestList(all.stdout).filter((n) => !ignored.has(n));
                return { id: b.id, relPath: b.rel, sha256: sha256File(b.abs) };
            });
        const helpers = [...helperBins.values()].map((h) => ({
            id: h.id,
            kind: h.kind,
            name: h.name,
            relPath: h.rel,
            sha256: sha256File(h.abs),
        }));
        const mainBin = binaries.find((b) => b.id === MAIN_BIN_ID);
        check(mainBin, `Missing ${MAIN_BIN_ID}`);
        const { allTests, lanes, estimatedMs } = planShards(testsByBinary);
        const active = binaries.filter((b) => (testsByBinary[b.id]?.length ?? 0) > 0);
        const hasExtras =
            active.some((b) => b.id !== MAIN_BIN_ID) || helpers.some((h) => h.kind !== 'example' || h.name !== 'fake-provider');
        const planDir = path.join(stageDir, 'plan');
        mkdirSync(path.join(planDir, 'lanes'), { recursive: true });
        writeFileSync(path.join(planDir, 'all.txt'), `${allTests.join('\n')}\n`);
        writeFileSync(
            path.join(planDir, 'meta.json'),
            `${JSON.stringify({ mainRelPath: mainBin?.relPath, mainSha256: mainBin?.sha256, totalIgnored, binaries: active })}\n`,
        );
        TEST_LANES.forEach((lane) => writeFileSync(path.join(planDir, 'lanes', `${lane}.txt`), `${(lanes[lane] ?? []).join('\n')}\n`));
        copyExec(path.join(desktopDir, String(mainBin?.relPath)), path.join(stageDir, 'program', 'desktop-tests'));
        const fp = helpers.find((h) => h.kind === 'example' && h.name === 'fake-provider');
        check(fp, 'Missing fake-provider');
        copyExec(path.join(desktopDir, String(fp?.relPath)), path.join(planDir, 'helpers', String(fp?.relPath)));
        active
            .filter((b) => b.id !== MAIN_BIN_ID)
            .forEach((b) => copyExec(path.join(desktopDir, b.relPath), path.join(stageDir, 'extras', b.relPath)));
        helpers
            .filter((h) => h.kind !== 'example' || h.name !== 'fake-provider')
            .forEach((h) => copyExec(path.join(desktopDir, h.relPath), path.join(stageDir, 'extras', h.relPath)));
        if (ghOut) {
            appendFileSync(ghOut, `test_binary_sha256=${mainBin?.sha256}\nhas_extras=${hasExtras}\n`);
        }
        process.stdout.write(`Planned ${allTests.length} runnable (${totalIgnored} ignored) sha256=${mainBin?.sha256.slice(0, 12)}\n`);
        TEST_LANES.forEach((lane) =>
            process.stdout.write(
                `  ${lane}: ${(lanes[lane] ?? []).length} tests${estimatedMs[lane] ? `, est ${(estimatedMs[lane] / 1000).toFixed(1)}s` : ''}\n`,
            ),
        );
    } else if (cmd === 'run') {
        const [lane = '', planArg = '', desktopArg = 'desktop', programArg = '', receiptArg = '', expectedSha = '', extrasArg = ''] = a;
        const desktopDir = path.resolve(desktopArg);
        const planDir = path.resolve(planArg);
        /** @type {{mainRelPath: string, mainSha256: string, binaries: Array<{id: string, relPath: string, sha256: string}>}} */
        const meta = JSON.parse(readFileSync(path.join(planDir, 'meta.json'), 'utf8'));
        check(!expectedSha || meta.mainSha256 === expectedSha, 'Main binary SHA mismatch');
        copyExec(path.resolve(programArg), path.join(desktopDir, meta.mainRelPath));
        if (existsSync(path.join(planDir, 'helpers'))) {
            cpSync(path.join(planDir, 'helpers'), desktopDir, { recursive: true });
        }
        if (extrasArg && existsSync(extrasArg)) {
            cpSync(path.resolve(extrasArg), desktopDir, { recursive: true });
        }
        const binById = new Map(meta.binaries.map((b) => [b.id, b]));
        /** @type {Map<string, string[]>} */
        const byBin = new Map();
        for (const qid of readFileSync(path.join(planDir, 'lanes', `${lane}.txt`), 'utf8')
            .split(/\r?\n/u)
            .filter(Boolean)) {
            const i = qid.indexOf('::');
            const list = byBin.get(qid.slice(0, i)) ?? [];
            list.push(qid.slice(i + 2));
            byBin.set(qid.slice(0, i), list);
        }
        const cpus = Math.max(2, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
        const t0 = Date.now();
        /** @type {string[]} */
        const passed = [];
        for (const [binId, names] of [...byBin.entries()].sort(([x], [y]) => x.localeCompare(y))) {
            const bin = binById.get(binId);
            check(bin, `Unknown binary ${binId}`);
            const exe = path.join(desktopDir, String(bin?.relPath));
            chmodSync(exe, 0o755);
            check(sha256File(exe) === bin?.sha256, `SHA mismatch for ${binId}`);
            const early = binId === MAIN_BIN_ID ? names.filter((n) => EARLY_START_TESTS.includes(n)) : [];
            const solo = binId === MAIN_BIN_ID ? names.filter((n) => SOLO_TESTS.includes(n)) : [];
            const rest = names.filter((n) => !early.includes(n) && !solo.includes(n));
            const threads = early.length > 0 ? Math.max(1, cpus - early.length) : undefined;
            const runs = [
                ...early.map((n) => runLibtest(exe, [n], desktopDir, 1)),
                ...(rest.length > 0 ? [runLibtest(exe, rest, desktopDir, threads)] : []),
            ];
            (await Promise.all(runs)).flat().forEach((n) => passed.push(`${binId}::${n}`));
            for (const n of solo) {
                (await runLibtest(exe, [n], desktopDir, 1)).forEach((ok) => passed.push(`${binId}::${ok}`));
            }
        }
        const runSeconds = Number(((Date.now() - t0) / 1000).toFixed(2));
        const timing = {
            setupSeconds: Number(process.env.SETUP_S || 0),
            downloadSeconds: Number(process.env.DOWNLOAD_S || 0),
            compileSeconds: 0,
            runSeconds,
        };
        mkdirSync(path.dirname(path.resolve(receiptArg)), { recursive: true });
        writeFileSync(
            path.resolve(receiptArg),
            `${JSON.stringify({ lane, mainSha256: meta.mainSha256, passed: passed.sort(), failed: [], timing })}\n`,
        );
        process.stdout.write(
            `TIMING lane=${lane} setup=${timing.setupSeconds}s download=${timing.downloadSeconds}s compile=0s run=${runSeconds}s tests=${passed.length}\n`,
        );
    } else if (cmd === 'verify') {
        const [planArg = '', receiptsArg = '', expectedMainSha256 = ''] = a;
        const planDir = path.resolve(planArg);
        const allTests = readFileSync(path.join(planDir, 'all.txt'), 'utf8').split(/\r?\n/u).filter(Boolean);
        const meta = JSON.parse(readFileSync(path.join(planDir, 'meta.json'), 'utf8'));
        const rDir = path.resolve(receiptsArg);
        const receipts = readdirSync(rDir, { recursive: true })
            .map((rel) => path.join(rDir, String(rel)))
            .filter((f) => f.endsWith('.json'))
            .map((f) => JSON.parse(readFileSync(f, 'utf8')));
        const s = verifyReceipts({
            allTests,
            mainSha256: meta.mainSha256,
            receipts,
            ...(expectedMainSha256 ? { expectedMainSha256 } : {}),
        });
        const report = [
            `## Desktop Linux Gate (${s.uniquePassed}/${s.total} tests exact-once, ${meta.totalIgnored} ignored, ${s.roundtripScenarios} roundtrip, sha256=${s.mainSha256.slice(0, 12)})`,
            ...(process.env.BUILD_TIMING ? [`- Build: ${process.env.BUILD_TIMING}`] : []),
            '| Lane | Count | Setup | Transfer | Compile | Run |',
            '|---|---:|---:|---:|---:|---:|',
            ...[...TEST_LANES, ROUNDTRIP_LANE].map((lane) => {
                const t = receipts.find((x) => x.lane === lane)?.timing ?? {};
                return `| ${lane} | ${lane === ROUNDTRIP_LANE ? `${s.roundtripScenarios} scenarios` : `${s.perLaneCounts[lane]} tests`} | ${t.setupSeconds ?? 0}s | ${t.downloadSeconds ?? 0}s | ${t.compileSeconds ?? 0}s | ${t.runSeconds ?? 0}s |`;
            }),
        ].join('\n');
        process.stdout.write(`${report}\n`);
        if (process.env.GITHUB_STEP_SUMMARY) {
            appendFileSync(process.env.GITHUB_STEP_SUMMARY, `\n${report}\n`);
        }
    } else {
        throw new Error('Usage: desktop-test-shards.mjs plan | run | verify ...');
    }
}

if (process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    main(process.argv.slice(2)).catch((err) => {
        process.stderr.write(`${err instanceof Error ? err.message : String(err)}\n`);
        process.exitCode = 1;
    });
}
