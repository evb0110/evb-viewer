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
import { chmodSync, copyFileSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

/** What this lane gives a test. Another name in its ignore note means that it runs elsewhere. */
const GIVEN = new Set(['EVB_PAGES_CHECK_DIR', 'EVB_NEXT_STORE_DIR', 'PILOT_EDIT_DIR']);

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

/** @typedef {{target: 'all' | 'windows' | 'not-windows', note: string}} IgnoreNote */

/**
 * The ignore notes of every test, by function name. The program lists no notes, so they are read from the sources.
 * @param {string} folder @returns {Map<string, IgnoreNote[]>}
 */
export function readIgnoreNotes(folder) {
    /** @type {Map<string, IgnoreNote[]>} */
    const notes = new Map();
    const pattern =
        /#\[\s*(?:cfg_attr\(\s*(not\(\s*windows\s*\)|windows)\s*,\s*)?ignore\s*=\s*"([^"]+)"\s*,?\s*\)?\s*\](?=[^;{}]*?\bfn (\w+))/gu;
    for (const entry of readdirSync(folder, { recursive: true, withFileTypes: true })) {
        if (!entry.isFile() || !entry.name.endsWith('.rs')) {
            continue;
        }
        const source = readFileSync(path.join(entry.parentPath, entry.name), 'utf8');
        for (const [, condition, note = '', name = ''] of source.matchAll(pattern)) {
            const target = !condition ? 'all' : condition.startsWith('not') ? 'not-windows' : 'windows';
            const list = notes.get(name) ?? [];
            list.push({ target, note });
            notes.set(name, list);
        }
    }
    return notes;
}

/** @param {string} note */
export function runsHere(note) {
    return note.startsWith('requires evb-engine') && (note.match(/\b[A-Z]\w*_\w+\b/gu) ?? []).every((need) => GIVEN.has(need));
}

/**
 * The tests of this lane, and any engine tests left out on this platform.
 * @param {string[]} names @param {Map<string, IgnoreNote[]>} notes @param {string} [platform]
 * @returns {{selected: string[], omitted: Array<{name: string, note: string}>}}
 */
export function planEngineTests(names, notes, platform = process.platform) {
    /** @param {string} name */
    const allOf = (name) => notes.get(name.split('::').at(-1) ?? '') ?? [];
    /** @param {string} name */
    const activeOf = (name) =>
        allOf(name).filter(({ target }) => target === 'all' || (platform === 'win32' ? target === 'windows' : target === 'not-windows'));
    const silent = names.filter((name) => new Set(activeOf(name).map((entry) => runsHere(entry.note))).size !== 1);
    if (silent.length > 0) {
        throw new Error(`Write what these ignored tests need into #[ignore = "..."], under a name of their own: ${silent.join(', ')}`);
    }
    const selected = names.filter((name) => activeOf(name).every((entry) => runsHere(entry.note)));
    if (selected.length === 0) {
        throw new Error('The test program has no engine tests');
    }
    const omitted = names
        .filter((name) => !selected.includes(name) && allOf(name).some((entry) => runsHere(entry.note)))
        .map((name) => ({ name, note: [...new Set(activeOf(name).map((entry) => entry.note))].join('; ') }));
    return { selected, omitted };
}

/** @param {string[]} names @param {Map<string, IgnoreNote[]>} notes @param {string} [platform] */
export function selectEngineTests(names, notes, platform = process.platform) {
    return planEngineTests(names, notes, platform).selected;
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

/** @param {{program: string, tools: string[], work: string, sources: string}} options */
export function runEngineTests({ program, tools, work, sources }) {
    const notes = readIgnoreNotes(sources);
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

    const listing = spawnSync(executable, ['--ignored', '--list'], { encoding: 'utf8' });
    if (listing.error || listing.status !== 0) {
        throw new Error(`Cannot list the engine tests: ${listing.error?.message ?? listing.stderr}`);
    }
    const { selected: names, omitted } = planEngineTests(readTestNames(listing.stdout), notes);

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
            env: {
                ...process.env,
                EVB_PAGES_CHECK_DIR: documents,
                EVB_NEXT_STORE_DIR: store,
                PILOT_EDIT_DIR: documents,
                EVB_ALL_CUT_SAVES: '1',
            },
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
    for (const entry of omitted) {
        process.stdout.write(`omitted ${entry.name}: ${entry.note}\n`);
    }
    const omittedNote = omitted.length > 0 ? ` (${omitted.length} omitted)` : '';
    process.stdout.write(`${names.length - failed.length} of ${names.length} engine tests passed${omittedNote}\n`);
    if (failed.length > 0) {
        throw new Error(`Engine tests failed:\n${failed.join('\n')}`);
    }
}

function main() {
    const { values } = parseArgs({
        options: {
            program: { type: 'string' },
            tools: { type: 'string', multiple: true },
            work: { type: 'string' },
            sources: { type: 'string' },
        },
    });
    if (!values.program || !values.tools || !values.work) {
        throw new Error('Usage: run-desktop-engine-tests.mjs --program <test program> --tools <folder>... --work <empty folder>');
    }
    runEngineTests({ program: values.program, tools: values.tools, work: values.work, sources: values.sources ?? DESKTOP });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    try {
        main();
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
