#!/usr/bin/env node

// Refuses new or changed size/count/byte limit constants in production code
// that lack a rationale comment explaining what resource they protect (memory,
// disk, IPC, or UI budget). Only lines added since the base revision are
// checked, so pre-existing constants never fail unrelated changes.

import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export const SIZE_LIMIT_FILE_PATTERN =
    /^(?!.*\/(?:vendor|target|tests)\/)(?!.*(?:[/_]tests?\.rs|\.(?:test|spec|generated)\.[cm]?[jt]s)$)(?!scripts\/check-size-limits\.mjs$)(?:(?:desktop|native)\/.*\.rs|(?:app|electron|packages|scripts|server)\/.*\.(?:[cm]?[jt]s|vue))$/u;

const LIMIT_NAME = /^(?:MAX_[A-Z0-9_]+|[A-Z0-9_]+_MAX_[A-Z0-9_]+|[A-Z0-9_]+_(?:LIMIT|CEILING|CAP|MAX))$/u;
const RUST_CONST = /^\s*(?:pub(?:\s*\([^)]*\))?\s+)?const\s+([A-Z][A-Z0-9_]*)\s*:\s*([^=]+?)\s*=\s*(.+)$/u;
const RUST_NON_LIMIT_TYPE = /(?:str|char|bool|&\[|\[u8|Option<\s*&)/u;
const JS_CONST = /^\s*(?:export\s+)?const\s+([A-Z][A-Z0-9_]*)\s*(?::\s*[^=]+)?=\s*(.+)$/u;
const JS_NON_LIMIT_VALUE = /^(?:['"`{\[/]|new\s+(?:RegExp|Map|Set)\b|true\b|false\b|null\b|undefined\b)/u;

/** @typedef {{ line: number, name: string, text: string }} ISizeLimitFinding */

/** @param {string} line */
const indentation = (line) => line.length - line.trimStart().length;

/**
 * The lines of a Rust file that are only compiled for tests. rustfmt closes a
 * module at the indentation it was opened with.
 *
 * @param {string[]} lines
 */
function rustTestLines(lines) {
    /** @type {Array<[number, number]>} */
    const ranges = [];
    for (let index = 0; index < lines.length; index += 1) {
        if (!/^\s*#\[cfg\((?:test|all\(.*\btest\b.*\))\)\]/u.test(lines[index] ?? '')) {
            continue;
        }
        let open = index + 1;
        while (/^\s*#\[/u.test(lines[open] ?? '')) {
            open += 1;
        }
        const header = lines[open] ?? '';
        if (!/\bmod\s+\w+\s*\{$/u.test(header)) {
            continue;
        }
        const closing = `${' '.repeat(indentation(header))}}`;
        const end = lines.findIndex((line, at) => at > open && line === closing);
        ranges.push([open, end < 0 ? lines.length : end]);
        index = end < 0 ? lines.length : end;
    }
    return (/** @type {number} */ index) => ranges.some(([start, end]) => index >= start && index <= end);
}

/** @param {string} commentText */
function isMeaningfulComment(commentText) {
    const cleaned = commentText
        .replace(/(?:^|\s)(?:\/\/[\/!]?|\/\*+|\*+\/?)/gu, ' ')
        .replace(/\b(?:todo|fixme|hack|xxx)\b:?/giu, ' ')
        .trim();
    const words = cleaned.split(/\s+/u).filter((token) => /^[A-Za-z][A-Za-z0-9'-]*[.,:;!?)]?$/u.test(token));
    return words.length >= 3;
}

/**
 * Checks whether a declaration line has an explanatory inline comment or a
 * comment block directly above it (skipping Rust attributes `#[...]`).
 *
 * @param {string[]} lines @param {number} index @param {boolean} isRust
 */
function hasRationaleComment(lines, index, isRust) {
    const current = lines[index] ?? '';
    const inlineMatch = /(?:\/\/.*|\/\*[\s\S]*\*\/)\s*$/u.exec(current);
    if (inlineMatch && isMeaningfulComment(inlineMatch[0])) {
        return true;
    }

    let cursor = index - 1;
    while (cursor >= 0 && isRust && /^\s*#\[/u.test(lines[cursor] ?? '')) {
        cursor -= 1;
    }
    if (cursor < 0) {
        return false;
    }

    const collected = [];
    const last = (lines[cursor] ?? '').trim();
    if (/^\/\//u.test(last)) {
        while (cursor >= 0 && /^\s*\/\//u.test(lines[cursor] ?? '')) {
            collected.unshift(lines[cursor] ?? '');
            cursor -= 1;
        }
    } else if (/\*\/$/u.test(last)) {
        while (cursor >= 0) {
            const line = lines[cursor] ?? '';
            collected.unshift(line);
            if (/^\s*\/\*/u.test(line)) {
                break;
            }
            cursor -= 1;
        }
    } else {
        return false;
    }
    return isMeaningfulComment(collected.join(' '));
}

/**
 * Finds size/count/byte limit constants in a source file that lack a rationale
 * comment explaining what resource they protect.
 *
 * @param {string} file @param {string} source
 * @returns {ISizeLimitFinding[]}
 */
export function findUndocumentedSizeLimits(file, source) {
    const lines = source.split(/\r?\n/u);
    const isRust = file.endsWith('.rs');
    const inTest = isRust ? rustTestLines(lines) : () => false;
    /** @type {ISizeLimitFinding[]} */
    const findings = [];

    lines.forEach((line, index) => {
        if (inTest(index) || /^\s*(?:\/\/|\/?\*)/u.test(line)) {
            return;
        }
        let name = null;
        if (isRust) {
            const match = RUST_CONST.exec(line);
            if (!match) {
                return;
            }
            const [, candidate, typeText, valueText] = match;
            if (!candidate || !LIMIT_NAME.test(candidate)) {
                return;
            }
            if (RUST_NON_LIMIT_TYPE.test(typeText ?? '') || /^\s*(?:b?"|r#*")/u.test(valueText ?? '')) {
                return;
            }
            name = candidate;
        } else {
            const match = JS_CONST.exec(line);
            if (!match) {
                return;
            }
            const [, candidate, valueText] = match;
            if (!candidate || !LIMIT_NAME.test(candidate)) {
                return;
            }
            if (JS_NON_LIMIT_VALUE.test((valueText ?? '').trim())) {
                return;
            }
            name = candidate;
        }

        if (!hasRationaleComment(lines, index, isRust)) {
            findings.push({
                line: index + 1,
                name,
                text: line.trim(),
            });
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
export function findNewUndocumentedSizeLimits(base, cwd = process.cwd()) {
    /** @param {string[]} args */
    const git = (args) => execFileSync('git', ['-c', 'core.quotePath=false', ...args], { cwd, encoding: 'utf8', maxBuffer: 1 << 30 });
    const { added, removed } = readAddedLines(
        git(['diff', '--no-ext-diff', '--no-color', '--src-prefix=a/', '--dst-prefix=b/', '-U0', '-M', base]),
    );
    const untracked = new Set(git(['ls-files', '--others', '--exclude-standard']).split('\n').filter(Boolean));
    return [...added.keys(), ...untracked]
        .filter((file) => SIZE_LIMIT_FILE_PATTERN.test(file) && existsSync(path.join(cwd, file)))
        .flatMap((file) =>
            findUndocumentedSizeLimits(file, readFileSync(path.join(cwd, file), 'utf8'))
                .filter(({ line, text }) => {
                    const lines = added.get(file);
                    const isNew = untracked.has(file) || Boolean(lines?.has(line));
                    return isNew && !removed.has(text);
                })
                .map((finding) => ({ file, ...finding })),
        );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const base = process.argv[2];
    if (!base) {
        console.error('Usage: node scripts/check-size-limits.mjs <base revision>');
        process.exit(2);
    }
    const findings = findNewUndocumentedSizeLimits(base);
    for (const { file, line, name, text } of findings) {
        console.error(`${file}:${line}  undocumented limit ${name}: ${text}`);
    }
    if (findings.length > 0) {
        console.error(
            `\n${findings.length} new size/count/byte limit(s) lack a rationale comment. Document directly above each limit what` +
                ' resource it protects (memory, disk, IPC, or UI budget), or stream per page/chunk instead of capping whole files.',
        );
        process.exit(1);
    }
}
