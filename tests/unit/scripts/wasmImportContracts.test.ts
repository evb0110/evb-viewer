import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { checkStagedWasmImportContracts } from '@scripts/check-wasm-import-contracts.mjs';
import { computeWasmBuildIdentity } from '@scripts/ensure-wasm-artifacts.mjs';
import { getCargoFingerprintEnvironment } from '@scripts/lib/build-environment.mjs';
import { BROWSER_WASM_ENGINES, WASM_ARTIFACTS } from '@scripts/wasm-artifacts.mjs';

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

    it('declares every staged browser WASM asset key in browserWasmAssets.generated.d.json.ts', () => {
        const declaration = readFileSync(
            new URL('../../../app/platform/browser/browserWasmAssets.generated.d.json.ts', import.meta.url),
            'utf8',
        );
        const declaredKeys = [...declaration.matchAll(/'([^']+)':\s*IBrowserWasmAssetEntry/gu)].map((match) => match[1]).sort();
        const manifestKeys = BROWSER_WASM_ENGINES.flatMap(({ members }) => members.map((member) => path.posix.basename(member))).sort();
        expect(declaredKeys).toEqual(manifestKeys);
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
            }),
        ).toEqual({
            CARGO_INCREMENTAL: '0',
            CARGO_PROFILE_RELEASE_INCREMENTAL: 'true',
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
