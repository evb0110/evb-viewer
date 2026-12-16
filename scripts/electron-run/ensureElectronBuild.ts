import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { projectRoot } from '@scripts/electron-run/projectRoot';

const ELECTRON_SOURCE_DIRS = ['electron', 'packages'] as const;
const ELECTRON_BUILD_SCRIPT = join('scripts', 'build-electron.mjs');
const ELECTRON_MAIN_OUTPUT = join('dist-electron', 'main.js');

function newestMtimeMsInDir(dirPath: string): number {
    if (!existsSync(dirPath)) {
        return 0;
    }
    let newest = 0;
    const stack = [dirPath];
    while (stack.length > 0) {
        const current = stack.pop();
        if (!current) {
            continue;
        }
        let entries;
        try {
            entries = readdirSync(current, { withFileTypes: true });
        } catch {
            continue;
        }
        for (const entry of entries) {
            if (entry.name === 'node_modules' || entry.name === '.git') {
                continue;
            }
            const fullPath = join(current, entry.name);
            if (entry.isDirectory()) {
                stack.push(fullPath);
            } else if (entry.isFile()) {
                try {
                    const mtime = statSync(fullPath).mtimeMs;
                    if (mtime > newest) {
                        newest = mtime;
                    }
                } catch {}
            }
        }
    }
    return newest;
}

export function isElectronBuildStale(root: string = projectRoot): boolean {
    const mainOutputPath = join(root, ELECTRON_MAIN_OUTPUT);
    if (!existsSync(mainOutputPath)) {
        return true;
    }
    let outputMtimeMs: number;
    try {
        outputMtimeMs = statSync(mainOutputPath).mtimeMs;
    } catch {
        return true;
    }

    const buildScriptPath = join(root, ELECTRON_BUILD_SCRIPT);
    if (existsSync(buildScriptPath)) {
        try {
            if (statSync(buildScriptPath).mtimeMs > outputMtimeMs) {
                return true;
            }
        } catch {
            return true;
        }
    }

    for (const dir of ELECTRON_SOURCE_DIRS) {
        if (newestMtimeMsInDir(join(root, dir)) > outputMtimeMs) {
            return true;
        }
    }

    return false;
}

function runNodeScript(scriptRelativePath: string, args: string[], root: string) {
    const result = spawnSync(process.execPath, [join(root, scriptRelativePath), ...args], {
        cwd: root,
        stdio: 'inherit',
    });
    if (result.error) {
        throw result.error;
    }
    if (result.status !== 0) {
        throw new Error(`node ${scriptRelativePath} ${args.join(' ')} failed with status ${String(result.status ?? 'unknown')}`);
    }
}

export function ensureElectronBuild(options: { noBuild?: boolean; root?: string } = {}): boolean {
    if (options.noBuild) {
        return false;
    }
    const root = options.root ?? projectRoot;
    if (!isElectronBuildStale(root)) {
        return false;
    }
    const startedAt = performance.now();
    runNodeScript('scripts/build-electron.mjs', [], root);
    runNodeScript('scripts/ensure-wasm-artifacts.mjs', ['--restore-only'], root);
    const elapsedSeconds = ((performance.now() - startedAt) / 1000).toFixed(2);
    console.log(`[electron:run] Rebuilt dist-electron and restored WASM artifacts (${elapsedSeconds}s)`);
    return true;
}
