#!/usr/bin/env node
/**
 * Runs the native app's `#[ignore]` tests that need the real `evb-engine`.
 *
 *   node scripts/ci/run-desktop-engine-tests.mjs --program <test program> --tools <folder>... --work <empty folder>
 *
 * The engine and its job launcher are copied beside the test program, where the
 * app looks for them. Every test runs in its own process with its own folders,
 * so one red test hides no other. A missing file, an empty list or a program
 * that ran no test is a failure: such a run proves nothing.
 */
import { spawn, spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, readdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

/** The test modules of desktop/ that this lane runs. */
export const ENGINE_TEST_MODULES = Object.freeze([
    'pilot_edit::page_process_tests',
    'pilot_edit::combine_process_tests',
    'pilot_edit::protected_process_tests',
    'scan::process_tests::turned_export',
    'viewport::agent::jobs::tests',
    'viewport::reader::tests',
    ...(process.platform === 'win32' ? ['assistant::process::tree_process_tests'] : []),
]);

/** Standalone regression tests from modules that also contain manual fixture tests. */
export const ENGINE_TEST_CASES = Object.freeze([
    'scan::process_tests::converting_a_blank_scan_reports_no_output_pages',
    'scan::process_tests::finished_scan_restarts_once',
    'selection::tests::the_whole_name_of_an_attached_file_in_the_text_is_a_link',
    'output::printing::tests::literal_preview_uses_the_actual_page_without_strict_extraction',
]);

/** Tests that assert on how fast a stop completes; run alone at the end so parallel load cannot distort them. */
export const SERIAL_ENGINE_TESTS = Object.freeze([
    'pilot_edit::combine_process_tests::cancel_stops_a_long_djvu_conversion_at_once_and_leaves_no_scratch',
    'pilot_edit::combine_process_tests::a_long_tiff_counts_its_pages_and_cancels_in_the_middle',
]);

export const DEFAULT_CONCURRENCY = 4;
const TEST_TIMEOUT_MS = 10 * 60 * 1000;
const SHOWN_LINES = 40;
/** How long a stop took, which is worth seeing in a green run too. */
const MEASURED = /stopped in |Engine job .* stopped:/u;
const MEASURED_WIDTH = 160;

/** @param {string} listing What the test program prints for `--list`. @returns {string[]} */
export function readTestNames(listing) {
    return listing.split(/\r?\n/u).flatMap((line) => (line.endsWith(': test') ? [line.slice(0, -': test'.length)] : []));
}

/** Require every selected module and named test, including after renames. @param {string[]} names */
export function assertEngineTestSelection(names) {
    const empty = ENGINE_TEST_MODULES.filter((module) => !names.some((name) => name.startsWith(`${module}::`)));
    empty.push(...ENGINE_TEST_CASES.filter((name) => !names.includes(name)));
    if (empty.length > 0) {
        throw new Error(`The test program has no engine tests in: ${empty.join(', ')}`);
    }
}

/** @param {{status: number | null, stdout: string}} result */
export function ranOneTest(result) {
    return result.status === 0 && /^test result: ok\. 1 passed; 0 failed;/mu.test(result.stdout);
}

/** @param {string} folder @param {string} name */
function findFile(folder, name) {
    const found = readdirSync(folder, { recursive: true, withFileTypes: true }).find((entry) => entry.isFile() && entry.name === name);
    return found && path.join(found.parentPath, found.name);
}

/**
 * Runs a single engine test in its own process and folders.
 * @param {string} executable
 * @param {string} work
 * @param {number} index
 * @param {string} name
 * @returns {Promise<{name: string, passed: boolean}>}
 */
function runOneEngineTest(executable, work, index, name) {
    const root = path.resolve(work, String(index));
    const documents = path.join(root, 'documents');
    const store = path.join(root, 'store');
    mkdirSync(documents, { recursive: true });
    mkdirSync(store, { recursive: true });
    const started = Date.now();
    return new Promise((resolve) => {
        const child = spawn(executable, [name, '--exact', '--ignored', '--nocapture'], {
            env: { ...process.env, EVB_PAGES_CHECK_DIR: documents, EVB_NEXT_STORE_DIR: store, EVB_ALL_CUT_SAVES: '1' },
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        let stdout = '';
        let stderr = '';
        /** @type {Error | null} */
        let spawnError = null;
        let timedOut = false;
        const timer = setTimeout(() => {
            timedOut = true;
            child.kill('SIGKILL');
        }, TEST_TIMEOUT_MS);
        child.stdout.on('data', (chunk) => {
            stdout += chunk.toString('utf8');
        });
        child.stderr.on('data', (chunk) => {
            stderr += chunk.toString('utf8');
        });
        child.on('error', (error) => {
            spawnError = error;
        });
        child.on('close', (status) => {
            clearTimeout(timer);
            const seconds = ((Date.now() - started) / 1000).toFixed(1);
            const extraError = timedOut ? `\nTimed out after ${TEST_TIMEOUT_MS}ms` : spawnError ? `\n${spawnError.message}` : '';
            const output = `${stdout}\n${stderr}${extraError}`;
            writeFileSync(path.resolve(work, `${index}.log`), `${name}\n${output}`);
            const passed = !timedOut && !spawnError && ranOneTest({ status, stdout });
            if (passed) {
                const measured = output.split(/\r?\n/u).filter((line) => MEASURED.test(line));
                process.stdout.write(
                    [`ok ${name} (${seconds} s)`, ...measured.map((line) => `    ${line.slice(0, MEASURED_WIDTH)}`), ''].join('\n'),
                );
            } else {
                process.stdout.write(`FAILED ${name} (${seconds} s)\n${output.trimEnd().split('\n').slice(-SHOWN_LINES).join('\n')}\n`);
            }
            resolve({ name, passed });
        });
    });
}

/** @param {{program: string, tools: string[], work: string, concurrency?: number}} options */
export async function runEngineTests({ program, tools, work, concurrency = DEFAULT_CONCURRENCY }) {
    const suffix = process.platform === 'win32' ? '.exe' : '';
    const bin = path.resolve(work, 'bin');
    mkdirSync(bin, { recursive: true });
    const executable = path.join(bin, `desktop-tests${suffix}`);
    copyFileSync(program, executable);
    chmodSync(executable, 0o755);
    for (const tool of ['evb-engine', 'evb-windows-job-launcher']) {
        const source = tools.map((folder) => findFile(folder, `${tool}${suffix}`)).find(Boolean);
        if (!source) {
            throw new Error(`${tool} is missing in ${tools.join(', ')}`);
        }
        const target = path.join(bin, `${tool}${suffix}`);
        copyFileSync(source, target);
        chmodSync(target, 0o755);
    }

    const listing = spawnSync(executable, ['--ignored', '--list', ...ENGINE_TEST_MODULES, ...ENGINE_TEST_CASES], { encoding: 'utf8' });
    if (listing.error || listing.status !== 0) {
        throw new Error(`Cannot list the engine tests: ${listing.error?.message ?? listing.stderr}`);
    }
    const names = readTestNames(listing.stdout);
    assertEngineTestSelection(names);

    const serialSet = new Set(SERIAL_ENGINE_TESTS);
    /** @type {Array<{index: number, name: string}>} */
    const parallel = [];
    /** @type {Array<{index: number, name: string}>} */
    const serial = [];
    for (const [index, name] of names.entries()) {
        (serialSet.has(name) ? serial : parallel).push({ index, name });
    }

    /** @type {string[]} */
    const failed = [];
    let cursor = 0;
    // Each program runs exactly one test. Limit the process pool itself.
    const booked = process.env.AGENT_ENV_BOOKED === '1' ? Number(process.env.RUST_TEST_THREADS) : 0;
    const limit = Number.isSafeInteger(booked) && booked > 0 ? Math.min(concurrency, booked) : concurrency;
    const workers = Math.max(1, Math.min(limit, parallel.length));
    await Promise.all(
        Array.from({ length: workers }, async () => {
            while (cursor < parallel.length) {
                const entry = parallel[cursor++];
                if (!entry) {
                    return;
                }
                const result = await runOneEngineTest(executable, work, entry.index, entry.name);
                if (!result.passed) {
                    failed.push(result.name);
                }
            }
        }),
    );

    for (const entry of serial) {
        const result = await runOneEngineTest(executable, work, entry.index, entry.name);
        if (!result.passed) {
            failed.push(result.name);
        }
    }

    process.stdout.write(`${names.length - failed.length} of ${names.length} engine tests passed\n`);
    if (failed.length > 0) {
        throw new Error(`Engine tests failed:\n${failed.join('\n')}`);
    }
}

async function main() {
    const { values } = parseArgs({
        options: { program: { type: 'string' }, tools: { type: 'string', multiple: true }, work: { type: 'string' } },
    });
    if (!values.program || !values.tools || !values.work) {
        throw new Error('Usage: run-desktop-engine-tests.mjs --program <test program> --tools <folder>... --work <empty folder>');
    }
    await runEngineTests({ program: values.program, tools: values.tools, work: values.work });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    main().catch((error) => {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    });
}
