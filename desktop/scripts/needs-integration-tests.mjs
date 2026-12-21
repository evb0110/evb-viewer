#!/usr/bin/env node
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

/**
 * Strips leading BOM, whitespace, and Rust line/block comments, then checks
 * whether a Rust integration test file declares a top-level
 * `#![cfg(target_os = "linux")]` inner attribute. Returns `false` on any
 * ambiguity so callers fail open.
 * @param {string} source
 * @returns {boolean}
 */
function isLinuxOnlyRustIntegrationTest(source) {
    let i = source.startsWith('\uFEFF') ? 1 : 0;
    const len = source.length;
    const skipTrivia = () => {
        while (i < len) {
            if (/\s/u.test(source[i] ?? '')) {
                i += 1;
                continue;
            }
            if (source.startsWith('//', i)) {
                const nl = source.indexOf('\n', i + 2);
                i = nl === -1 ? len : nl + 1;
                continue;
            }
            if (source.startsWith('/*', i)) {
                let depth = 1;
                i += 2;
                while (i < len && depth > 0) {
                    if (source.startsWith('/*', i)) {
                        depth += 1;
                        i += 2;
                    } else if (source.startsWith('*/', i)) {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if (depth > 0) {
                    return false;
                }
                continue;
            }
            break;
        }
        return true;
    };

    while (i < len) {
        if (!skipTrivia()) {
            return false;
        }
        if (!source.startsWith('#![', i)) {
            break;
        }
        const start = i;
        i += 3;
        let depth = 1;
        let inString = false;
        while (i < len && depth > 0) {
            const ch = source[i] ?? '';
            if (inString) {
                if (ch === '\\') {
                    i += 2;
                    continue;
                }
                if (ch === '"') {
                    inString = false;
                }
                i += 1;
                continue;
            }
            if (ch === '"') {
                inString = true;
                i += 1;
                continue;
            }
            if (ch === '[') {
                depth += 1;
            } else if (ch === ']') {
                depth -= 1;
            }
            i += 1;
        }
        if (depth !== 0) {
            return false;
        }
        const attr = source.slice(start, i);
        if (/^#!\[\s*cfg\s*\(\s*target_os\s*=\s*"linux"\s*\)\s*\]$/u.test(attr)) {
            return true;
        }
    }
    return false;
}

/**
 * Reports whether `evb-desktop` has any Cargo integration test target that can
 * run on `runnerOs`. On non-Linux hosts, running `--lib --bins` when every
 * integration test under `desktop/tests/` is `#![cfg(target_os = "linux")]`
 * avoids compiling and linking the non-test `evb-viewer-next` binary solely to
 * populate `CARGO_BIN_EXE_evb-viewer-next` for an empty test binary. Always
 * fails open (`true`) on Linux, explicit `[[test]]` manifest targets, read
 * errors, or any non-Linux integration test target.
 * @param {string} desktopDir
 * @param {string} runnerOs
 * @returns {boolean}
 */
export function needsDesktopIntegrationTestsForOs(desktopDir, runnerOs) {
    if (String(runnerOs).toLowerCase() === 'linux') {
        return true;
    }
    try {
        const cargoTomlPath = path.join(desktopDir, 'Cargo.toml');
        if (existsSync(cargoTomlPath)) {
            const cargoToml = readFileSync(cargoTomlPath, 'utf8');
            if (/^\s*\[\[test\]\]/mu.test(cargoToml)) {
                return true;
            }
        }
        const testsDir = path.join(desktopDir, 'tests');
        if (!existsSync(testsDir)) {
            return false;
        }
        const entries = readdirSync(testsDir, { withFileTypes: true });
        /** @type {string[]} */
        const testEntrypoints = [];
        for (const entry of entries) {
            if (entry.isFile() && entry.name.endsWith('.rs')) {
                testEntrypoints.push(path.join(testsDir, entry.name));
            } else if (entry.isDirectory()) {
                const nestedMain = path.join(testsDir, entry.name, 'main.rs');
                if (existsSync(nestedMain)) {
                    testEntrypoints.push(nestedMain);
                }
            }
        }
        for (const testFile of testEntrypoints) {
            const content = readFileSync(testFile, 'utf8');
            if (!isLinuxOnlyRustIntegrationTest(content)) {
                return true;
            }
        }
        return false;
    } catch {
        return true;
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const desktopDir = process.argv[2] ?? process.cwd();
    const runnerOs = process.argv[3] ?? process.env.RUNNER_OS ?? process.platform;
    process.stdout.write(needsDesktopIntegrationTestsForOs(desktopDir, runnerOs) ? 'true\n' : 'false\n');
}
