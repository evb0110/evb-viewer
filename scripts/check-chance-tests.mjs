#!/usr/bin/env node

// Refuses new test lines whose result depends on chance: fixed sleeps, fixed
// ports, shared temporary folders and real clocks. Only lines added since the
// base are read, so older tests never fail somebody else's change.
//
// A test that needs one of these says why, on the line or directly above it:
//     // chance-ok: the operating system gives no event for this

import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

// The test of this check quotes what it refuses.
export const CHANCE_TEST_FILE_PATTERN =
    /^(?!tests\/unit\/scripts\/chanceTests\.test\.ts$)(?:tests\/.*\.(?:[cm]?[jt]s|vue)|(?!.*\/vendor\/)(?:desktop|native|scripts)\/.*\.(?:rs|test\.[cm]?[jt]s))$/u;

export const RUST_SLEEP_ALLOWLIST_URL = new URL('./rust-test-sleep-allowlist.json', import.meta.url);

const REASON = /(?:\/\/|\/\*|#)\s*chance-ok:\s*\S/u;
const WAITING_LOOP = /^\s*(?:let [^=]+=\s*)?(?:'\w+:\s*)?(?:while|loop|do)\b/u;
const RUST_TEST_ATTR = /^\s*#\[(?:cfg\((?:test|all\(.*\btest\b.*\))\)|(?:[\w:]+::)?test\b)/u;
const RUST_SKIPPED_DIRS = new Set(['vendor', 'target', 'node_modules', '.git']);
const ASSERTION = /\b(?:expect|assert(?:_eq|_ne)?!?)\s*(?:\(|$)/u;
// An upper limit fails on a busy machine and "now" is another moment by the time
// it is compared. A lower limit holds on every machine.
const CLOCK_LIMITS = [
    /\belapsed(?:\(\)|\b)(?:\.as_\w+\(\))?\s*<=?(?!<)/u,
    /(?:\b(?:Date|performance)\.now\(\)|(?:elapsed|duration)\w*\s*\))[^;]*\.toBeLessThan(?:OrEqual)?\(/iu,
    /\.to(?:Be|Equal|StrictEqual)\(\s*(?:Date\.now|new Date)\(\)/u,
    /\bassert_eq!\([^;]*\b(?:SystemTime|Local|Utc|Zoned)::now\(\)/u,
];
const MAX_STATEMENT_LINES = 12;

/** @typedef {{ line: number, end: number, kind: string, advice: string, text: string }} IChanceFinding */

const ADVICE = {
    sleep: 'wait for the event itself, or poll for it until a deadline',
    port: 'listen on port 0 and read the port that was given',
    temp: 'make a folder of its own (mkdtemp, or the process id and a counter in the name)',
    clock: 'pass the time in, use fake timers, or check what happened instead of how long it took',
};

/** @param {string} line */
const indentation = (line) => line.length - line.trimStart().length;

/** @param {string} line */
const isComment = (line) => /^\s*(?:\/\/|\/?\*|#(?!\[))/u.test(line);

/**
 * The lines of a Rust file that are only compiled for tests. rustfmt closes a
 * module at the indentation it was opened with.
 *
 * @param {string} file @param {string[]} lines
 */
function rustTestLines(file, lines) {
    if (/(?:^|\/)tests\/|(?:^|[/_])tests?\.rs$/u.test(file)) {
        return () => true;
    }
    /** @type {Array<[number, number]>} */
    const ranges = [];
    for (let index = 0; index < lines.length; index += 1) {
        if (!RUST_TEST_ATTR.test(lines[index] ?? '')) {
            continue;
        }
        let open = index;
        while (open < lines.length) {
            const trimmed = (lines[open] ?? '').trim();
            if (trimmed.startsWith('#[')) {
                let depth = 0;
                do {
                    for (const ch of lines[open] ?? '') {
                        if (ch === '[') {
                            depth += 1;
                        } else if (ch === ']') {
                            depth -= 1;
                        }
                    }
                    open += 1;
                } while (depth > 0 && open < lines.length);
                continue;
            }
            if (trimmed === '' || trimmed.startsWith('///')) {
                open += 1;
                continue;
            }
            break;
        }
        const header = lines[open] ?? '';
        const isMod = /\bmod\s+\w+\s*\{$/u.test(header);
        const isFn = /\bfn\s+\w+/u.test(header);
        if (!isMod && !isFn) {
            continue;
        }
        const closing = `${' '.repeat(indentation(header))}}`;
        const end = lines.findIndex((line, at) => at > open && line === closing);
        ranges.push([open, end < 0 ? lines.length : end]);
        index = end < 0 ? lines.length : end;
    }
    return (/** @type {number} */ index) => ranges.some(([start, end]) => index >= start && index <= end);
}

/**
 * Whether the line is repeated by a loop of the same function. A pause between
 * two looks at a condition is how a test waits for something without an event.
 *
 * @param {string[]} lines @param {number} index @param {RegExp} loop
 */
function repeatsInLoop(lines, index, loop) {
    let depth = indentation(lines[index] ?? '');
    for (let at = index - 1; at >= 0 && depth > 0; at -= 1) {
        const line = lines[at] ?? '';
        if (line.trim() === '' || indentation(line) >= depth) {
            continue;
        }
        depth = indentation(line);
        // A long condition puts the brace on a line of its own.
        let header = at;
        while (header > 0 && (/^\s*[{)]/u.test(lines[header] ?? '') || indentation(lines[header] ?? '') > depth)) {
            header -= 1;
        }
        if (loop.test(lines[header] ?? '')) {
            return true;
        }
        if (/\bfn \w+|^\s*(?:it|test)(?:\.\w+)*\(/u.test(line)) {
            return false;
        }
    }
    return false;
}

/** The text of the statement that starts at a line, and its last line. @param {string[]} lines @param {number} start */
function statementFrom(lines, start) {
    let end = start;
    while (end + 1 < lines.length && end - start < MAX_STATEMENT_LINES && !/;\s*(?:\/\/.*)?$/u.test(lines[end] ?? '')) {
        end += 1;
    }
    return { end, text: lines.slice(start, end + 1).join('\n') };
}

/** @param {string} line @param {boolean} [bareSleep] */
function sleeps(line, bareSleep = false) {
    if (/\b(?:thread::sleep|tokio::time::sleep|(?:smol::)?Timer::after)\(/u.test(line)) {
        return true;
    }
    if (bareSleep && /(?<![.\w:])sleep\s*\(/u.test(line)) {
        return true;
    }
    if (/\.waitForTimeout\(/u.test(line)) {
        return true;
    }
    // A timer that ends a race or fails a wait carries a value; a bare pause only resolves.
    const pause = /\bsetTimeout\(\s*(\w+)\s*,\s*([^)]+)/u.exec(line);
    if (pause && /\bnew Promise\b/u.test(line)) {
        return !/^[01]\s*$/u.test(pause[2] ?? '');
    }
    return /\bawait (?:sleep|delay|setTimeout)\(\s*(?!0\b)[\w.]/u.test(line);
}

/** @param {string} line */
function usesFixedPort(line) {
    return (
        /\.listen\(\s*(?:\{\s*port:\s*)?[1-9]\d{1,4}\b/u.test(line) ||
        /\bbind\(\s*"[^"]*:[1-9]\d{1,4}"/u.test(line) ||
        /\bbind\(\s*\(.*,\s*[1-9][\d_]{1,5}\s*\)/u.test(line)
    );
}

/** @param {string} text the line with the one before it, which may open `mkdtemp(` or `format!(` */
function sharesTemporaryFolder(text) {
    if (/mkdtemp/u.test(text)) {
        return false;
    }
    return (
        /\btemp_dir\(\)\s*\.join\(\s*"[^"]*"/u.test(text) ||
        /\bjoin\(\s*(?:os\.)?tmpdir\(\)\s*,\s*(?:'[^']*'|"[^"]*")/u.test(text) ||
        /\b(?:write|writeFile|mkdir|create_dir|create_dir_all)(?:Sync)?\(\s*(['"])\/tmp\//u.test(text)
    );
}

/**
 * @param {string} file @param {string} source
 * @returns {IChanceFinding[]}
 */
export function findChanceTests(file, source) {
    const lines = source.split(/\r?\n/u);
    const isRust = file.endsWith('.rs');
    const inTest = isRust ? rustTestLines(file, lines) : () => true;
    const bareSleep = isRust && /\buse\s+(?:std::thread|tokio::time)::(?:sleep\b|\{[^}]*\bsleep\b)/u.test(source);
    /** @type {IChanceFinding[]} */
    const findings = [];
    lines.forEach((line, index) => {
        if (isComment(line) || !inTest(index) || REASON.test(line) || REASON.test(lines[index - 1] ?? '')) {
            return;
        }
        /** @param {keyof typeof ADVICE} kind @param {number} [end] */
        const report = (kind, end = index) => {
            findings.push({ line: index + 1, end: end + 1, kind, advice: ADVICE[kind], text: line.trim() });
        };
        if (sleeps(line, bareSleep) && !repeatsInLoop(lines, index, WAITING_LOOP)) {
            report('sleep');
        }
        if (usesFixedPort(line)) {
            report('port');
        }
        // The call that makes the name unique may stand on the line before.
        const previous = lines[index - 1] ?? '';
        if (sharesTemporaryFolder(line) && !/mkdtemp/u.test(previous)) {
            report('temp');
        }
        if (ASSERTION.test(line)) {
            const { end, text } = statementFrom(lines, index);
            const limited = CLOCK_LIMITS.some((limit) => limit.test(text));
            // Inside a waiting loop the limit only ends the wait.
            if (limited && !repeatsInLoop(lines, index, WAITING_LOOP)) {
                report('clock', end);
            }
        }
    });
    return findings;
}

/**
 * The lines a unified diff adds to each file, and the texts it takes away: a
 * line that only moved is not new.
 *
 * @param {string} diff
 */
export function readAddedLines(diff) {
    /** @type {Map<string, Set<number>>} */
    const added = new Map();
    /** @type {Set<string>} */
    const removed = new Set();
    /** @type {Set<number>} */
    let current = new Set();
    let line = 0;
    let inHeader = true;
    for (const text of diff.split('\n')) {
        if (text.startsWith('diff --git ')) {
            inHeader = true;
        } else if (inHeader && text.startsWith('+++ b/')) {
            current = new Set();
            added.set(text.slice('+++ b/'.length).replace(/\t$/u, ''), current);
        } else if (text.startsWith('@@ ')) {
            inHeader = false;
            line = Number(/\+(\d+)/u.exec(text)?.[1]);
        } else if (!inHeader && text.startsWith('+')) {
            current.add(line);
            line += 1;
        } else if (!inHeader && text.startsWith('-')) {
            removed.add(text.slice(1).trim());
        }
    }
    return { added, removed };
}

/** @param {string} base @param {string} cwd */
export function findNewChanceTests(base, cwd = process.cwd()) {
    /** @param {string[]} args */
    const git = (args) => execFileSync('git', ['-c', 'core.quotePath=false', ...args], { cwd, encoding: 'utf8', maxBuffer: 1 << 30 });
    const { added, removed } = readAddedLines(
        git(['diff', '--no-ext-diff', '--no-color', '--src-prefix=a/', '--dst-prefix=b/', '-U0', '-M', base]),
    );
    const untracked = new Set(git(['ls-files', '--others', '--exclude-standard']).split('\n').filter(Boolean));
    return [...added.keys(), ...untracked]
        .filter((file) => CHANCE_TEST_FILE_PATTERN.test(file) && existsSync(path.join(cwd, file)))
        .flatMap((file) =>
            findChanceTests(file, readFileSync(path.join(cwd, file), 'utf8'))
                .filter(({ line, end, text }) => {
                    const lines = added.get(file);
                    const isNew = untracked.has(file) || [...(lines ?? [])].some((at) => at >= line && at <= end);
                    return isNew && !removed.has(text);
                })
                .map((finding) => ({ file, ...finding })),
        );
}

/**
 * Collects all `.rs` files under `desktop/` and `native/`, skipping `vendor/` and `target/`.
 *
 * @param {string} cwd
 */
function listRustFiles(cwd) {
    /** @type {string[]} */
    const found = [];
    /** @param {string} absDir @param {string} relPrefix */
    const walk = (absDir, relPrefix) => {
        for (const entry of readdirSync(absDir, { withFileTypes: true })) {
            if (entry.isSymbolicLink()) {
                continue;
            }
            const rel = relPrefix ? `${relPrefix}/${entry.name}` : entry.name;
            if (entry.isDirectory()) {
                if (!RUST_SKIPPED_DIRS.has(entry.name)) {
                    walk(path.join(absDir, entry.name), rel);
                }
            } else if (entry.isFile() && entry.name.endsWith('.rs')) {
                found.push(rel);
            }
        }
    };
    for (const root of ['desktop', 'native']) {
        const abs = path.join(cwd, root);
        if (existsSync(abs)) {
            walk(abs, root);
        }
    }
    return found.sort();
}

/**
 * Counts remaining fixed sleeps in Rust tests across `desktop/` and `native/`.
 *
 * @param {string} [cwd]
 */
export function collectRustTestSleeps(cwd = process.cwd()) {
    /** @type {Map<string, IChanceFinding[]>} */
    const byFile = new Map();
    for (const file of listRustFiles(cwd)) {
        const sleepFindings = findChanceTests(file, readFileSync(path.join(cwd, file), 'utf8')).filter(
            (finding) => finding.kind === 'sleep',
        );
        if (sleepFindings.length > 0) {
            byFile.set(file, sleepFindings);
        }
    }
    return byFile;
}

/**
 * Compares all Rust test fixed sleeps against the allow-list. New unlisted files
 * or counts above the allow-list fail; shrinking below the allow-list passes.
 *
 * @param {string} [cwd]
 * @param {Record<string, number>} [allowlist]
 */
export function findRustSleepAllowlistViolations(
    cwd = process.cwd(),
    allowlist = /** @type {Record<string, number>} */ (JSON.parse(readFileSync(RUST_SLEEP_ALLOWLIST_URL, 'utf8'))),
) {
    /** @type {Array<{ file: string, allowed: number, actual: number, findings: IChanceFinding[] }>} */
    const violations = [];
    for (const [file, findings] of collectRustTestSleeps(cwd)) {
        const allowed = Object.hasOwn(allowlist, file) ? (allowlist[file] ?? 0) : 0;
        if (findings.length > allowed) {
            violations.push({ file, allowed, actual: findings.length, findings });
        }
    }
    return violations;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const arg = process.argv[2];
    if (!arg) {
        console.error('Usage: node scripts/check-chance-tests.mjs <base revision | --rust-sleeps>');
        process.exit(2);
    }
    let failed = false;
    if (arg !== '--rust-sleeps') {
        const findings = findNewChanceTests(arg);
        for (const { file, line, kind, advice, text } of findings) {
            console.error(`${file}:${line}  ${kind}: ${text}\n    Instead: ${advice}.`);
        }
        if (findings.length > 0) {
            console.error(
                `\n${findings.length} new test line(s) can pass or fail by chance. Repair them, or say why it has to be so in a comment` +
                    ' on the line or directly above it: // chance-ok: <reason>',
            );
            failed = true;
        }
    }
    const sleepViolations = findRustSleepAllowlistViolations();
    for (const { file, allowed, actual, findings } of sleepViolations) {
        const lines = findings.map(({ line }) => line).join(', ');
        console.error(
            `${file}  rust-sleep-allowlist: ${actual} fixed sleep(s) in tests (allowed ${allowed}; lines ${lines})\n` +
                `    Instead: ${ADVICE.sleep}.`,
        );
    }
    if (sleepViolations.length > 0) {
        console.error(
            `\n${sleepViolations.length} Rust test file(s) exceed scripts/rust-test-sleep-allowlist.json. ` +
                'Wait on an event or deadline loop, or annotate with // chance-ok: <reason>.',
        );
        failed = true;
    }
    if (failed) {
        process.exit(1);
    }
}
