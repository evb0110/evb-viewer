#!/usr/bin/env node
/**
 * Runs the native app's `#[ignore]` tests that need the real `evb-engine`.
 *
 *   node scripts/ci/run-desktop-engine-tests.mjs --program <test program> --tools <folder>... --fixtures <folder> --work <empty folder>
 *
 * The engine and its job launcher are copied beside the test program, where the
 * app looks for them. Every ignored test runs, except the ones named below, so a
 * new one needs no entry here and cannot be forgotten. Each has its own process,
 * folders and copy of the fixtures (write-engine-test-fixtures.mjs), so one red
 * test hides no other. A missing file, an empty list or a program that ran no
 * test is a failure: such a run proves nothing.
 */
import { execFile } from 'node:child_process';
import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { parseArgs, promisify } from 'node:util';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

const execFileAsync = promisify(execFile);

/** Ignored tests that are not tests of the app against the engine, by exact name. */
export const NOT_ENGINE_TESTS = Object.freeze({
    'roundtrip::adapter': 'the child half of scripts/release/roundtrip',
    'workspace::session::tests::recovery::the_first_window_after_a_crash_with_a_large_file': 'a measurement that needs 5 GB of disk',
    'store::tests::foreign::measure_a_large_save': 'a measurement by hand',
    'ocr::models::tests::pinned_models_download_from_evb_ocr_models': 'downloads every model',
    'assistant::secrets::tests::system_credential_service_round_trip': 'writes to the credential service of the system',
    'search::tests::worker_answers_windows_from_the_real_engine': 'a probe that prints answers for a named file',
    'search::tests::probe_view_session_replies': 'a probe that prints answers for a named file',
});

/** The same, for tests that the Windows program does not have. */
export const NOT_ENGINE_TESTS_OFF_WINDOWS = Object.freeze({
    'application::instance::predecessor::posix::tests::waiting_viewer': 'the child half of the live owner test',
    'ocr::models::tests::ocr_p10_repair_real_pinned_model_and_recognize_generated_pdf': 'needs a chosen engine, model and file',
    'assistant::chat::tests::as5_spike_real_claude_cli': 'talks to a real assistant',
});

/** The same, for tests that only the Windows program has. */
export const NOT_ENGINE_TESTS_ON_WINDOWS = Object.freeze({
    'application::graphics::tests::processes::crash_child': 'the child half of the driver crash test',
    'application::graphics::tests::processes::no_drawing_child': 'the child half of the driver message test',
    'application::instance::tests::start_with_an_unusable_temporary_folder': 'the child half of the temporary folder test',
    'probe::teardown::tests::drill_child': 'the child half of the driver drill',
});

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');
const WORKERS = 2;
const TEST_TIMEOUT_MS = 10 * 60 * 1000;
const SHOWN_LINES = 40;
/** How long a stop took, which is worth seeing in a green run too. */
const MEASURED = /stopped in |Engine job .* stopped:/u;
const MEASURED_WIDTH = 160;

/** @param {string} listing What the test program prints for `--list`. @returns {string[]} */
export function readTestNames(listing) {
    return listing.split(/\r?\n/u).flatMap((line) => (line.endsWith(': test') ? [line.slice(0, -': test'.length)] : []));
}

/**
 * @param {string[]} names @param {Record<string, string>} excluded
 * @returns {string[]}
 */
export function selectEngineTests(names, excluded) {
    const gone = Object.keys(excluded).filter((name) => !names.includes(name));
    if (gone.length > 0) {
        throw new Error(`These tests are gone, so their exclusions must go too: ${gone.join(', ')}`);
    }
    const selected = names.filter((name) => !Object.hasOwn(excluded, name));
    if (selected.length === 0) {
        throw new Error('The test program has no engine tests');
    }
    return selected;
}

/** @param {boolean} windows */
export function exclusionsFor(windows) {
    return { ...NOT_ENGINE_TESTS, ...(windows ? NOT_ENGINE_TESTS_ON_WINDOWS : NOT_ENGINE_TESTS_OFF_WINDOWS) };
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
 * @param {string} executable @param {string[]} args @param {NodeJS.ProcessEnv} env
 * @returns {Promise<{status: number | null, stdout: string, output: string}>}
 */
async function execute(executable, args, env) {
    try {
        const { stdout, stderr } = await execFileAsync(executable, args, {
            cwd: path.join(REPO_ROOT, 'desktop'),
            env,
            killSignal: 'SIGKILL',
            maxBuffer: 256 * 1024 * 1024,
            timeout: TEST_TIMEOUT_MS,
        });
        return { status: 0, stdout, output: `${stdout}\n${stderr}` };
    } catch (error) {
        const { code, stdout = '', stderr = '' } = /** @type {{code?: unknown, stdout?: string, stderr?: string}} */ (error);
        const status = typeof code === 'number' ? code : null;
        return { status, stdout, output: `${stdout}\n${stderr}\n${status === null ? getCliErrorMessage(error) : ''}` };
    }
}

/** @param {{program: string, tools: string[], fixtures: string, work: string}} options */
export async function runEngineTests({ program, tools, fixtures, work }) {
    const windows = process.platform === 'win32';
    const suffix = windows ? '.exe' : '';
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
    for (const folder of ['ocr', 'scan']) {
        if (!existsSync(path.join(fixtures, folder))) {
            throw new Error(`The ${folder} fixtures are missing in ${fixtures}`);
        }
    }

    const listing = await execute(executable, ['--ignored', '--list'], process.env);
    if (listing.status !== 0) {
        throw new Error(`Cannot list the engine tests: ${listing.output}`);
    }
    const names = selectEngineTests(readTestNames(listing.stdout), exclusionsFor(windows));

    /** @type {string[]} */
    const failed = [];
    const queue = [...names.entries()];
    const worker = async () => {
        for (let next = queue.shift(); next !== undefined; next = queue.shift()) {
            const [index, name] = next;
            const root = path.resolve(work, String(index));
            const folder = (/** @type {string} */ part) => path.join(root, part);
            cpSync(fixtures, root, { recursive: true });
            for (const part of ['pages', 'edits', 'store', 'temporary']) {
                mkdirSync(folder(part));
            }
            const started = Date.now();
            const result = await execute(executable, [name, '--exact', '--ignored', '--nocapture'], {
                ...process.env,
                EVB_PAGES_CHECK_DIR: folder('pages'),
                PILOT_EDIT_DIR: folder('edits'),
                EVB_NEXT_STORE_DIR: folder('store'),
                EVB_OCR_CHECK_DIR: folder('ocr'),
                EVB_SCAN_CHECK_DIR: folder('scan'),
                EVB_ALL_CUT_SAVES: '1',
                TMPDIR: folder('temporary'),
                TEMP: folder('temporary'),
                TMP: folder('temporary'),
            });
            const seconds = ((Date.now() - started) / 1000).toFixed(1);
            writeFileSync(path.resolve(work, `${index}.log`), `${name}\n${result.output}`);
            if (ranOneTest(result)) {
                const measured = result.output.split(/\r?\n/u).filter((line) => MEASURED.test(line));
                process.stdout.write(
                    [`ok ${name} (${seconds} s)`, ...measured.map((line) => `    ${line.slice(0, MEASURED_WIDTH)}`), ''].join('\n'),
                );
            } else {
                failed.push(name);
                process.stdout.write(
                    `FAILED ${name} (${seconds} s)\n${result.output.trimEnd().split('\n').slice(-SHOWN_LINES).join('\n')}\n`,
                );
            }
            // Some tests write gigabytes. A file that a dead helper still holds does not matter here.
            rmSync(root, { recursive: true, force: true, maxRetries: 5 });
        }
    };
    await Promise.all(Array.from({ length: WORKERS }, worker));
    process.stdout.write(`${names.length - failed.length} of ${names.length} engine tests passed\n`);
    if (failed.length > 0) {
        throw new Error(`Engine tests failed:\n${failed.join('\n')}`);
    }
}

async function main() {
    const { values } = parseArgs({
        options: {
            program: { type: 'string' },
            tools: { type: 'string', multiple: true },
            fixtures: { type: 'string' },
            work: { type: 'string' },
        },
    });
    if (!values.program || !values.tools || !values.fixtures || !values.work) {
        throw new Error(
            'Usage: run-desktop-engine-tests.mjs --program <test program> --tools <folder>... --fixtures <folder> --work <empty folder>',
        );
    }
    await runEngineTests({ program: values.program, tools: values.tools, fixtures: values.fixtures, work: values.work });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    try {
        await main();
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
