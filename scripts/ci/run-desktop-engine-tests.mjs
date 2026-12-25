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
import { spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, readdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

/**
 * How the names of the tests of desktop/ that this lane runs begin: a whole module, or some tests of one.
 * The other ignored tests of `search::tests` are tools that want a PDF from the person who starts them.
 */
export const ENGINE_TESTS = Object.freeze([
    'pilot_edit::page_process_tests::',
    'pilot_edit::combine_process_tests::',
    'pilot_edit::protected_process_tests::',
    'assistant::bridge::tests::real_engine_',
    'search::tests::real_engine_',
    'search::visual::tests::shifted_pointed_hits_',
]);

const TEST_TIMEOUT_MS = 10 * 60 * 1000;
const SHOWN_LINES = 40;

/** @param {string} listing What the test program prints for `--list`. @returns {string[]} */
export function readTestNames(listing) {
    return listing.split(/\r?\n/u).flatMap((line) => (line.endsWith(': test') ? [line.slice(0, -': test'.length)] : []));
}

/** Every beginning must still match a test, or a renamed one would drop out unseen. @param {string[]} names */
export function assertNoTestsAreMissing(names) {
    const empty = ENGINE_TESTS.filter((start) => !names.some((name) => name.startsWith(start)));
    if (empty.length > 0) {
        throw new Error(`The test program has no engine tests named: ${empty.join(', ')}`);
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

/** @param {{program: string, tools: string[], work: string}} options */
export function runEngineTests({ program, tools, work }) {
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

    const listing = spawnSync(executable, ['--ignored', '--list', ...ENGINE_TESTS], { encoding: 'utf8' });
    if (listing.error || listing.status !== 0) {
        throw new Error(`Cannot list the engine tests: ${listing.error?.message ?? listing.stderr}`);
    }
    const names = readTestNames(listing.stdout);
    assertNoTestsAreMissing(names);

    const failed = [];
    for (const [index, name] of names.entries()) {
        const root = path.resolve(work, String(index));
        const documents = path.join(root, 'documents');
        const store = path.join(root, 'store');
        mkdirSync(documents, { recursive: true });
        mkdirSync(store, { recursive: true });
        const started = Date.now();
        const result = spawnSync(executable, [name, '--exact', '--ignored', '--nocapture'], {
            encoding: 'utf8',
            env: { ...process.env, EVB_PAGES_CHECK_DIR: documents, EVB_NEXT_STORE_DIR: store, EVB_ALL_CUT_SAVES: '1' },
            maxBuffer: 256 * 1024 * 1024,
            timeout: TEST_TIMEOUT_MS,
        });
        const seconds = ((Date.now() - started) / 1000).toFixed(1);
        const output = `${result.stdout}\n${result.stderr}${result.error ? `\n${result.error.message}` : ''}`;
        writeFileSync(path.resolve(work, `${index}.log`), `${name}\n${output}`);
        if (ranOneTest(result)) {
            process.stdout.write(`ok ${name} (${seconds} s)\n`);
        } else {
            failed.push(name);
            process.stdout.write(`FAILED ${name} (${seconds} s)\n${output.trimEnd().split('\n').slice(-SHOWN_LINES).join('\n')}\n`);
        }
    }
    process.stdout.write(`${names.length - failed.length} of ${names.length} engine tests passed\n`);
    if (failed.length > 0) {
        throw new Error(`Engine tests failed:\n${failed.join('\n')}`);
    }
}

function main() {
    const { values } = parseArgs({
        options: { program: { type: 'string' }, tools: { type: 'string', multiple: true }, work: { type: 'string' } },
    });
    if (!values.program || !values.tools || !values.work) {
        throw new Error('Usage: run-desktop-engine-tests.mjs --program <test program> --tools <folder>... --work <empty folder>');
    }
    runEngineTests({ program: values.program, tools: values.tools, work: values.work });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    try {
        main();
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
