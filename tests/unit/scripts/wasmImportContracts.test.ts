import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { assertBrowserWasmImportContract, checkStagedWasmImportContracts } from '@scripts/check-wasm-import-contracts.mjs';
import { computeWasmBuildIdentity, computeWasmCacheKey } from '@scripts/ensure-wasm-artifacts.mjs';
import { getCargoFingerprintEnvironment } from '@scripts/lib/build-environment.mjs';
import { BROWSER_WASM_ENGINES, PREBUILT_WASM_FILES, REQUIRED_WEB_WASM_ASSETS, WASM_ARTIFACTS } from '@scripts/wasm-artifacts.mjs';

describe('staged WASM import contracts', () => {
    it('rejects a replaced PDF reader even when the replacement has valid WASM', () => {
        const root = mkdtempSync(path.join(tmpdir(), 'evb-wasm-contract-'));
        try {
            mkdirSync(path.join(root, 'public'));
            cpSync(new URL('../../../public/wasm/', import.meta.url), path.join(root, 'public/wasm'), { recursive: true });
            const reader = path.join(root, 'public/wasm/evb-pdf-reader.wasm');
            writeFileSync(reader, readFileSync(path.join(root, 'public/wasm/evb-pdf-tile.wasm')));
            expect(() => checkStagedWasmImportContracts(root)).toThrow('evb-pdf-reader.wasm does not match its pinned size and SHA-256');
        } finally {
            rmSync(root, { force: true, recursive: true });
        }
    });

    it('enforces pinned digests and ABIs on both D9 reader modules and rejects cross-swaps', () => {
        expect(PREBUILT_WASM_FILES.map((file) => file.publicRelativePath)).toEqual([
            'public/wasm/evb-pdf-reader.wasm',
            'public/wasm/evb-pdf-tile.wasm',
        ]);
        const readerBytes = readFileSync(new URL('../../../public/wasm/evb-pdf-reader.wasm', import.meta.url));
        const tileBytes = readFileSync(new URL('../../../public/wasm/evb-pdf-tile.wasm', import.meta.url));
        expect(() => assertBrowserWasmImportContract('public/wasm/evb-pdf-reader.wasm', readerBytes)).not.toThrow();
        expect(() => assertBrowserWasmImportContract('public/wasm/evb-pdf-tile.wasm', tileBytes)).not.toThrow();
        expect(() => assertBrowserWasmImportContract('public/wasm/evb-pdf-reader.wasm', tileBytes)).toThrow(
            'evb-pdf-reader.wasm does not match its pinned size and SHA-256',
        );
        expect(() => assertBrowserWasmImportContract('public/wasm/evb-pdf-tile.wasm', readerBytes)).toThrow(
            'evb-pdf-tile.wasm does not match its pinned size and SHA-256',
        );
    });

    it('declares every staged browser WASM asset key in browserWasmAssets.generated.d.json.ts', () => {
        const declaration = readFileSync(
            new URL('../../../app/platform/browser/browserWasmAssets.generated.d.json.ts', import.meta.url),
            'utf8',
        );
        const declaredKeys = [...declaration.matchAll(/'([^']+)':\s*IBrowserWasmAssetEntry/gu)].map((match) => match[1]).sort();
        const manifestKeys = BROWSER_WASM_ENGINES.flatMap(({ members }) => members.map((member) => path.posix.basename(member))).sort();
        expect(manifestKeys).toEqual([
            'evb-djvu.wasm',
            'evb-engine-threads.wasm',
            'evb-engine.wasm',
            'evb-pdf-search.wasm',
            'evb-pdf-tile.wasm',
        ]);
        expect(REQUIRED_WEB_WASM_ASSETS.map(({ relativePath }) => path.posix.basename(relativePath)).sort()).toEqual(
            [...manifestKeys, 'evb-pdf-reader.wasm'].sort(),
        );
        expect(declaredKeys).toEqual(manifestKeys);
    });

    it('keeps WASM cache keys identical across worker counts and non-release profile settings', () => {
        const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
        const withWorkers = (workers: string): NodeJS.ProcessEnv => ({
            HOME: process.env.HOME,
            PATH: process.env.PATH,
            CARGO_BUILD_JOBS: workers,
            CARGO_PROFILE_DEV_DEBUG: '0',
            CARGO_PROFILE_TEST_DEBUG: '0',
            RUSTC_WRAPPER: '',
            RUST_TEST_THREADS: workers,
        });
        expect(getCargoFingerprintEnvironment(withWorkers('4'))).toEqual({});
        expect(getCargoFingerprintEnvironment({ CARGO_PROFILE_RELEASE_LTO: 'fat', RUSTC_WRAPPER: 'sccache' })).toEqual({
            CARGO_PROFILE_RELEASE_LTO: 'fat',
            RUSTC_WRAPPER: 'sccache',
        });

        const plainEnv: NodeJS.ProcessEnv = { HOME: process.env.HOME, PATH: process.env.PATH };
        for (const artifact of WASM_ARTIFACTS) {
            expect(computeWasmBuildIdentity(repoRoot, artifact, withWorkers('4'))).toBe(
                computeWasmBuildIdentity(repoRoot, artifact, plainEnv),
            );
            expect(computeWasmCacheKey(repoRoot, artifact, withWorkers('4'))).toBe(
                computeWasmCacheKey(repoRoot, artifact, withWorkers('8')),
            );
        }
    });

    it('keeps WASM build identities identical when Swatinem/rust-cache exports CARGO_INCREMENTAL=0', () => {
        expect(getCargoFingerprintEnvironment({ CARGO_INCREMENTAL: '0', RUSTFLAGS: '-C opt-level=3' })).toEqual({
            RUSTFLAGS: '-C opt-level=3',
        });
        expect(getCargoFingerprintEnvironment({ CARGO_INCREMENTAL: '1' })).toEqual({
            CARGO_INCREMENTAL: '1',
        });
        expect(
            getCargoFingerprintEnvironment({
                CARGO_INCREMENTAL: '0',
                CARGO_PROFILE_RELEASE_INCREMENTAL: 'true',
                EVB_CARGO_NODE: '/home/runner/evb-toolchain/node/bin/node',
                EVB_CARGO_RUSTFLAGS: '["-C","target-feature=+simd128"]',
            }),
        ).toEqual({
            CARGO_INCREMENTAL: '0',
            CARGO_PROFILE_RELEASE_INCREMENTAL: 'true',
            EVB_CARGO_RUSTFLAGS: '["-C","target-feature=+simd128"]',
        });

        const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
        const baseEnv: NodeJS.ProcessEnv = { ...process.env };
        delete baseEnv.CARGO_INCREMENTAL;
        delete baseEnv.CARGO_PROFILE_RELEASE_INCREMENTAL;
        const missEnv: NodeJS.ProcessEnv = { ...baseEnv, CARGO_INCREMENTAL: '0' };

        for (const artifact of WASM_ARTIFACTS) {
            expect(computeWasmBuildIdentity(repoRoot, artifact, missEnv)).toBe(computeWasmBuildIdentity(repoRoot, artifact, baseEnv));
        }
    });
});
