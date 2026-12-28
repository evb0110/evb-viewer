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

/** The test modules of desktop/ that this lane runs. */
export const ENGINE_TEST_MODULES = Object.freeze([
    'pilot_edit::page_process_tests',
    'pilot_edit::combine_process_tests',
    'pilot_edit::protected_process_tests',
    'pilot_edit::tests',
    'scan::job::tests',
    'scan::process_tests::turned_export',
    'viewport::agent::jobs::tests',
    'viewport::reader::tests',
    'viewport::scan::shared_copy_tests',
    ...(process.platform === 'win32' ? ['assistant::process::tree_process_tests'] : []),
]);

const TEST_TIMEOUT_MS = 10 * 60 * 1000;
const SHOWN_LINES = 40;
/** Cargo starts the tests here too, and some read their samples from it. */
const DESKTOP = fileURLToPath(new URL('../../desktop', import.meta.url));
/** How long a stop took, which is worth seeing in a green run too. */
const MEASURED = /stopped in |Engine job .* stopped:/u;
const MEASURED_WIDTH = 160;

/** @param {string} listing What the test program prints for `--list`. @returns {string[]} */
export function readTestNames(listing) {
    return listing.split(/\r?\n/u).flatMap((line) => (line.endsWith(': test') ? [line.slice(0, -': test'.length)] : []));
}

/** Every module must still have tests, or a renamed one would drop out unseen. @param {string[]} names */
export function assertEveryModuleHasTests(names) {
    const empty = ENGINE_TEST_MODULES.filter((module) => !names.some((name) => name.startsWith(`${module}::`)));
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

    const listing = spawnSync(executable, ['--ignored', '--list', ...ENGINE_TEST_MODULES], { encoding: 'utf8' });
    if (listing.error || listing.status !== 0) {
        throw new Error(`Cannot list the engine tests: ${listing.error?.message ?? listing.stderr}`);
    }
    const names = readTestNames(listing.stdout);
    assertEveryModuleHasTests(names);

    const failed = [];
    for (const [index, name] of names.entries()) {
        const root = path.resolve(work, String(index));
        const documents = path.join(root, 'documents');
        const store = path.join(root, 'store');
        mkdirSync(documents, { recursive: true });
        mkdirSync(store, { recursive: true });
        const started = Date.now();
        const result = spawnSync(executable, [name, '--exact', '--ignored', '--nocapture'], {
            cwd: DESKTOP,
            encoding: 'utf8',
            env: { ...process.env, EVB_PAGES_CHECK_DIR: documents, EVB_NEXT_STORE_DIR: store, EVB_ALL_CUT_SAVES: '1' },
            maxBuffer: 256 * 1024 * 1024,
            timeout: TEST_TIMEOUT_MS,
        });
        const seconds = ((Date.now() - started) / 1000).toFixed(1);
        const output = `${result.stdout}\n${result.stderr}${result.error ? `\n${result.error.message}` : ''}`;
        writeFileSync(path.resolve(work, `${index}.log`), `${name}\n${output}`);
        if (ranOneTest(result)) {
            const measured = output.split(/\r?\n/u).filter((line) => MEASURED.test(line));
            process.stdout.write(
                [`ok ${name} (${seconds} s)`, ...measured.map((line) => `    ${line.slice(0, MEASURED_WIDTH)}`), ''].join('\n'),
            );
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
