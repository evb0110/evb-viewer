import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

const tempDirs: string[] = [];

function runWarningCheck(logContent: string) {
    const dir = mkdtempSync(join(tmpdir(), 'evb-build-warnings-'));
    tempDirs.push(dir);
    const logPath = join(dir, 'build.log');
    writeFileSync(logPath, logContent, 'utf8');
    return spawnSync(process.execPath, [resolve(process.cwd(), 'scripts/check-build-warnings.mjs'), logPath], {
        cwd: process.cwd(),
        encoding: 'utf8',
    });
}

describe('check-build-warnings', () => {
    afterEach(() => {
        while (tempDirs.length > 0) {
            const dir = tempDirs.pop();
            if (dir) {
                rmSync(dir, { recursive: true, force: true });
            }
        }
    });

    it('passes when the build log contains only allowlisted warnings', () => {
        const result = runWarningCheck(
            [
                '[info] Building client...',
                "WARN [plugin nuxt:module-preload-polyfill] Sourcemap is likely to be incorrect: a plugin (nuxt:module-preload-polyfill) was used to transform files, but didn't generate a sourcemap for the transformation. Consult the plugin documentation for help",
                'ℹ ✓ built in 4.00s',
            ].join('\n'),
        );
        expect(result.status).toBe(0);
        expect(result.stdout).toContain('Build warning check passed: 1 known warning(s).');
    });

    it('fails when the build log contains an unexpected warning', () => {
        const result = runWarningCheck(
            [
                '[info] Building client...',
                'WARN [vite:css] Unexpected synthetic CSS warning that is not allowlisted',
                'ℹ ✓ built in 4.00s',
            ].join('\n'),
        );
        expect(result.status).toBe(1);
        expect(result.stderr).toContain('Build warning check failed. Unknown warnings found:');
        expect(result.stderr).toContain('Unexpected synthetic CSS warning');
    });

    // Cargo builds evb-engine's declared cdylib beside its `evb-engine`
    // binary, and on Windows MSVC both name their PDB `evb_engine.pdb`.
    // Release builds strip symbols, so only this one collision is known.
    const windowsEnginePdbCollision = (pdbName: string) =>
        [
            '   Compiling evb-engine v0.1.0 (D:\\a\\evb-viewer\\evb-viewer\\native\\evb-engine)',
            `warning: output filename collision at D:\\a\\evb-viewer\\evb-viewer\\native\\target\\x86_64-pc-windows-msvc\\release\\deps\\${pdbName}`,
            '  |',
            '  = note: the bin target `evb-engine` in package `evb-engine v0.1.0 (D:\\a\\evb-viewer\\evb-viewer\\native\\evb-engine)` has the same output filename as the lib target `evb_engine` in package `evb-engine v0.1.0 (D:\\a\\evb-viewer\\evb-viewer\\native\\evb-engine)`',
            '  = note: if this looks unexpected, it may be a bug in Cargo. Please file a bug report at https://github.com/rust-lang/cargo/issues/ with as much information as you can provide.',
            '  = note: cargo 1.92.0 (344c4567c 2025-10-21) running on `x86_64-pc-windows-msvc` target `x86_64-pc-windows-msvc`',
            '    Finished `release` profile [optimized] target(s) in 13m 25s',
        ].join('\n');

    it("passes Cargo's Windows PDB collision between the evb-engine binary and library", () => {
        const result = runWarningCheck(windowsEnginePdbCollision('evb_engine.pdb'));
        expect(result.status).toBe(0);
    });

    it('fails on any other output filename collision', () => {
        const result = runWarningCheck(windowsEnginePdbCollision('evb_engine.dll'));
        expect(result.status).toBe(1);
        expect(result.stderr).toContain('output filename collision');
    });

    it('fails if the retired #pdfjsFillableField PostCSS warning reappears', () => {
        const result = runWarningCheck(
            [
                '[info] Building client...',
                'WARN [vite:css][postcss] SvgoParserError: <input>:1:291: Text data outside of root node. #pdfjsFillableField',
                'ℹ ✓ built in 4.00s',
            ].join('\n'),
        );
        expect(result.status).toBe(1);
        expect(result.stderr).toContain('#pdfjsFillableField');
    });

    it('fails on Cargo or proc-macro lowercase warning blocks and stops at Cargo status lines', () => {
        const result = runWarningCheck(
            [
                '   Compiling evb-pdf-page-ops v0.1.0 (/repo/native/pdf-page-ops)',
                'warning: failed to parse serde attribute',
                '  |',
                '  | deserialize_with =',
                '  |',
                '  = note: ts-rs failed to parse this attribute. It will be ignored.',
                '   Compiling evb-engine v0.1.0 (/repo/native/evb-engine)',
            ].join('\n'),
        );
        expect(result.status).toBe(1);
        expect(result.stderr).toContain('warning: failed to parse serde attribute');
        expect(result.stderr).toContain('deserialize_with =');
        expect(result.stderr).not.toContain('Compiling evb-engine');
    });

    it('fails on esbuild warning headers', () => {
        const result = runWarningCheck(
            ['▲ [WARNING] Ignoring this import because the target is not supported [ignored-bare-import]', ''].join('\n'),
        );
        expect(result.status).toBe(1);
        expect(result.stderr).toContain('▲ [WARNING] Ignoring this import');
    });
});
