import { existsSync, mkdirSync, mkdtempSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    CACHE_MTIMES_FILENAME,
    checkDesktopCacheSizeCap,
    checkDesktopRegistryCacheSizeCap,
    computeDesktopCargoCacheKeys,
    packWindowsCargoTars,
    pruneDesktopCargoCache,
    restoreCacheMtimes,
    unpackWindowsCargoTars,
    writeCacheMtimesManifest,
} from '@scripts/ci/desktop-cargo-cache.mjs';

const tempDirs: string[] = [];

function createFixtureRepo() {
    const dir = mkdtempSync(path.join(tmpdir(), 'desktop-cargo-cache-'));
    tempDirs.push(dir);
    const write = (rel: string, content: string) => {
        const abs = path.join(dir, rel);
        mkdirSync(path.dirname(abs), { recursive: true });
        writeFileSync(abs, content, 'utf8');
        return abs;
    };
    write(
        'desktop/Cargo.lock',
        [
            'version = 4',
            '',
            '[[package]]',
            'name = "dep"',
            'version = "1.0.0"',
            '',
            '[[package]]',
            'name = "serde_derive"',
            'version = "1.0.210"',
            '',
            '[[package]]',
            'name = "gpui_platform_windows"',
            'version = "0.3.0"',
            '',
            '[[package]]',
            'name = "evb-updater"',
            'version = "0.1.0"',
            '',
        ].join('\n'),
    );
    write('desktop/Cargo.toml', '[package]\nname = "evb-desktop"\n');
    write('desktop/crates/evb-mcp-input/Cargo.toml', '[package]\nname = "evb-mcp-input"\n');
    write('desktop/crates/evb-mcp-input/src/lib.rs', 'pub mod input;\n');
    write('desktop/updater/Cargo.toml', '[package]\nname = "evb-updater"\n');
    write('desktop/updater/src/lib.rs', 'pub fn updater() {}\n');
    write('desktop/vendor/evb_pointer/Cargo.toml', '[package]\nname = "evb-pointer"\n');
    write('desktop/vendor/gpui_platform_linux/src/lib.rs', 'pub fn linux_patch() {}\n');
    write('desktop/.cargo/config.toml', '# config\n');
    write('desktop/rust-toolchain.toml', '[toolchain]\nchannel = "1.100.0"\n');
    write('desktop/build.rs', 'fn main() {}\n');
    write('desktop/scripts/export-shell.mjs', 'export {};\n');
    write('packages/i18n-app/locales.ts', 'export const LOCALES = [];\n');
    return { dir, write };
}

afterEach(() => {
    while (tempDirs.length > 0) {
        rmSync(tempDirs.pop()!, { recursive: true, force: true });
    }
});

describe('desktop-cargo-cache', () => {
    it('keeps restoreKey stable when only path-dep sources change while moving exact key, and isolates rustc + env', () => {
        const { dir, write } = createFixtureRepo();
        const base = computeDesktopCargoCacheKeys({
            repoRoot: dir,
            cacheName: 'desktop-debug',
            target: 'x86_64-unknown-linux-gnu',
            platform: 'Linux',
            arch: 'X64',
            rustcVersion: 'rustc 1.100.0 (abc)',
            env: { CARGO_PROFILE_DEV_DEBUG: '0' },
        });

        // Editing a vendored patch changes exact key (vendorHash) while keeping restoreKey warm.
        write('desktop/vendor/gpui_platform_linux/src/lib.rs', 'pub fn linux_patch() { /* v2 */ }\n');
        const afterVendorEdit = computeDesktopCargoCacheKeys({
            repoRoot: dir,
            cacheName: 'desktop-debug',
            target: 'x86_64-unknown-linux-gnu',
            platform: 'Linux',
            arch: 'X64',
            rustcVersion: 'rustc 1.100.0 (abc)',
            env: { CARGO_PROFILE_DEV_DEBUG: '0' },
        });
        expect(afterVendorEdit.restoreKey).toBe(base.restoreKey);
        expect(afterVendorEdit.key).not.toBe(base.key);
        expect(afterVendorEdit.registryKey).toBe(base.registryKey);
        expect(base.registryKey).toMatch(/^desktop-cargo-registry-v1-[0-9a-f]{8}$/u);

        // Editing a workspace member crate under desktop/crates/ also moves exact key while keeping restoreKey warm.
        write('desktop/crates/evb-mcp-input/src/lib.rs', 'pub mod input;\n// v2\n');
        const afterWorkspaceCrateEdit = computeDesktopCargoCacheKeys({
            repoRoot: dir,
            cacheName: 'desktop-debug',
            target: 'x86_64-unknown-linux-gnu',
            platform: 'Linux',
            arch: 'X64',
            rustcVersion: 'rustc 1.100.0 (abc)',
            env: { CARGO_PROFILE_DEV_DEBUG: '0' },
        });
        expect(afterWorkspaceCrateEdit.restoreKey).toBe(base.restoreKey);
        expect(afterWorkspaceCrateEdit.key).not.toBe(afterVendorEdit.key);
        expect(afterWorkspaceCrateEdit.registryKey).toBe(base.registryKey);

        // Changing RUSTFLAGS or active rustc version moves restoreKey cleanly while keeping the shared registry key stable.
        const afterLinkerChange = computeDesktopCargoCacheKeys({
            repoRoot: dir,
            cacheName: 'desktop-debug',
            target: 'x86_64-unknown-linux-gnu',
            platform: 'Linux',
            arch: 'X64',
            rustcVersion: 'rustc 1.100.0 (abc)',
            env: { CARGO_PROFILE_DEV_DEBUG: '0', CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS: '-C link-arg=-fuse-ld=lld' },
        });
        expect(afterLinkerChange.restoreKey).not.toBe(base.restoreKey);
        expect(afterLinkerChange.registryKey).toBe(base.registryKey);
    });

    it('restores mtimes only for byte-identical path-dep inputs and leaves modified files fresh', () => {
        const { dir, write } = createFixtureRepo();
        const unchanged = path.join(dir, 'desktop/vendor/gpui_platform_linux/src/lib.rs');
        const modified = path.join(dir, 'desktop/updater/src/lib.rs');
        const oldSec = 1_700_000_000;
        utimesSync(unchanged, oldSec, oldSec);
        utimesSync(modified, oldSec, oldSec);

        const targetDir = path.join(dir, 'desktop', 'target');
        const saved = writeCacheMtimesManifest({ repoRoot: dir, targetDir });
        expect(saved.fileCount).toBeGreaterThanOrEqual(4);
        expect(existsSync(path.join(targetDir, CACHE_MTIMES_FILENAME))).toBe(true);

        // Simulate fresh actions/checkout giving both files a newer timestamp, with one file modified.
        const checkoutSec = 1_800_000_000;
        utimesSync(unchanged, checkoutSec, checkoutSec);
        write('desktop/updater/src/lib.rs', 'pub fn updater() { /* changed */ }\n');
        utimesSync(modified, checkoutSec, checkoutSec);

        const stats = restoreCacheMtimes({ repoRoot: dir, targetDir });
        expect(stats.changed).toBe(1);
        expect(stats.restored).toBe(saved.fileCount - 1);
        expect(Math.round(statSync(unchanged).mtimeMs / 1000)).toBe(oldSec);
        expect(Math.round(statSync(modified).mtimeMs / 1000)).toBe(checkoutSec);
    });

    it('prunes leaf evb-desktop, orphan crates, dropped build dirs, git, and registry/src while enforcing size caps across tar pack/unpack', async () => {
        const { dir, write } = createFixtureRepo();
        const target = 'x86_64-pc-windows-msvc';
        const targetDir = path.join(dir, 'desktop', 'target');
        const cargoHome = path.join(dir, '.cargo');

        write(`desktop/target/${target}/debug/build/evb-desktop/leaf.bin`, 'leaf');
        write(`desktop/target/${target}/debug/build/dropped-crate/stale.rlib`, 'stale');
        write(`desktop/target/${target}/debug/build/gpui_platform_windows/keep.rlib`, 'keep-gpui');
        write(`desktop/target/${target}/debug/build/evb-mcp-input/keep.rlib`, 'keep-mcp-input');
        write(`desktop/target/${target}/debug/build/evb-updater/keep.rlib`, 'keep-updater');
        write(`desktop/target/${target}/debug/evb-viewer-next.exe`, 'exe');
        write(`desktop/target/${target}/debug/incremental/session`, 'inc');
        write('desktop/target/debug/build/serde_derive/proc.so', 'proc');
        write('.cargo/registry/src/index.crates.io/big.rs', 'unpacked-src');
        write('.cargo/git/checkouts/old/lib.rs', 'old-git');
        write('.cargo/registry/cache/index.crates.io/dep-1.0.0.crate', 'crate-bytes');
        write('.cargo/registry/cache/index.crates.io/orphan-0.1.0.crate', 'orphan-bytes');
        write('.cargo/registry/index/index.crates.io/meta', 'idx');

        const pruned = pruneDesktopCargoCache({ repoRoot: dir, targetDir, cargoHome, target, profile: 'debug' });
        expect(pruned.prunedOrphanCrates).toBe(1);
        expect(pruned.prunedDroppedBuilds).toBe(1);
        expect(existsSync(path.join(targetDir, target, 'debug/build/evb-desktop'))).toBe(false);
        expect(existsSync(path.join(targetDir, target, 'debug/build/dropped-crate'))).toBe(false);
        expect(existsSync(path.join(targetDir, target, 'debug/evb-viewer-next.exe'))).toBe(false);
        expect(existsSync(path.join(targetDir, target, 'debug/incremental'))).toBe(false);
        expect(existsSync(path.join(cargoHome, 'registry/src'))).toBe(false);
        expect(existsSync(path.join(cargoHome, 'git'))).toBe(false);
        expect(existsSync(path.join(cargoHome, 'registry/cache/index.crates.io/orphan-0.1.0.crate'))).toBe(false);
        expect(existsSync(path.join(targetDir, target, 'debug/build/gpui_platform_windows/keep.rlib'))).toBe(true);
        expect(existsSync(path.join(targetDir, target, 'debug/build/evb-mcp-input/keep.rlib'))).toBe(true);
        expect(existsSync(path.join(targetDir, target, 'debug/build/evb-updater/keep.rlib'))).toBe(true);
        expect(existsSync(path.join(cargoHome, 'registry/cache/index.crates.io/dep-1.0.0.crate'))).toBe(true);

        const withinCap = checkDesktopCacheSizeCap({
            targetDir,
            target,
            profile: 'debug',
            cacheName: 'desktop-test',
        });
        expect(withinCap.withinCap).toBe(true);
        expect(withinCap.totalBytes).toBeGreaterThan(0);

        const regWithinCap = checkDesktopRegistryCacheSizeCap({ cargoHome });
        expect(regWithinCap.withinCap).toBe(true);
        expect(regWithinCap.totalBytes).toBeGreaterThan(0);

        const overCap = checkDesktopCacheSizeCap({
            targetDir,
            target,
            profile: 'debug',
            cacheName: 'desktop-test',
            maxBytes: 16,
        });
        expect(overCap.withinCap).toBe(false);

        const tarDir = path.join(dir, '.cache/target-tar');
        const registryTarDir = path.join(dir, '.cache/registry-tar');
        await packWindowsCargoTars({ targetDir, cargoHome, target, profile: 'debug', tarDir, registryTarDir });
        expect(existsSync(path.join(tarDir, 'desktop-target.tar'))).toBe(true);
        expect(existsSync(path.join(registryTarDir, 'cargo-registry.tar'))).toBe(true);

        // Simulate fresh runner unpacking from the two disjoint tar directories.
        rmSync(targetDir, { recursive: true, force: true });
        rmSync(cargoHome, { recursive: true, force: true });
        const restored = await unpackWindowsCargoTars({ repoRoot: dir, targetDir, cargoHome, tarDir, registryTarDir });
        expect(restored.restored).toBeGreaterThanOrEqual(4);
        expect(existsSync(path.join(tarDir, 'desktop-target.tar'))).toBe(false);
        expect(existsSync(path.join(registryTarDir, 'cargo-registry.tar'))).toBe(false);
        expect(existsSync(path.join(targetDir, target, 'debug/build/gpui_platform_windows/keep.rlib'))).toBe(true);
        expect(existsSync(path.join(targetDir, 'debug/build/serde_derive/proc.so'))).toBe(true);
        expect(existsSync(path.join(cargoHome, 'registry/cache/index.crates.io/dep-1.0.0.crate'))).toBe(true);
    });
});
