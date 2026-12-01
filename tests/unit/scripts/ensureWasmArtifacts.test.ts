import {mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {assertWasmArtifactsCurrent, findPrebuiltWasmFilesToFetch} from '@scripts/ensure-wasm-artifacts.mjs';
import {getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, TESSERACT_ENGINE_REVISION, WASM_ARTIFACTS} from '@scripts/wasm-artifacts.mjs';

const {fakeBytes} = vi.hoisted(() => ({fakeBytes: (label: string) => `fake bytes of ${label}`}));

// Pin each prebuilt file to small stand-in bytes, so the test does not need the real engines on disk.
vi.mock('@scripts/wasm-artifacts.mjs', async (importOriginal) => {
    const original = await importOriginal<typeof import('@scripts/wasm-artifacts.mjs')>();
    const {createHash} = await import('node:crypto');
    return {
        ...original,
        PREBUILT_WASM_FILES: original.PREBUILT_WASM_FILES.map((file) => ({
            ...file,
            sha256: createHash('sha256').update(fakeBytes(file.label)).digest('hex'),
        })),
    };
});

const tempRoots: string[] = [];

afterEach(() => {
    for (const root of tempRoots.splice(0)) {
        rmSync(root, {force: true, recursive: true});
    }
});

/** A checkout without native/ sources whose every browser WASM file is present and current. */
function createCurrentRoot() {
    const root = mkdtempSync(path.join(tmpdir(), 'evb-ensure-wasm-'));
    tempRoots.push(root);
    const write = (relativePath: string, content: string) => {
        mkdirSync(path.dirname(path.join(root, relativePath)), {recursive: true});
        writeFileSync(path.join(root, relativePath), content);
    };
    for (const artifact of WASM_ARTIFACTS) {
        write(artifact.publicRelativePath, 'built');
    }
    for (const file of PREBUILT_WASM_FILES) {
        for (const publicRelativePath of getPrebuiltWasmPublicPaths(file)) {
            write(publicRelativePath, fakeBytes(file.label));
        }
    }
    return root;
}

describe('ensure-wasm-artifacts prebuilt staleness', () => {
    const revisionedEnginePath = `public/wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.wasm`;

    it('accepts a checkout whose prebuilt files all match their pins', () => {
        const root = createCurrentRoot();
        expect(findPrebuiltWasmFilesToFetch(root)).toEqual([]);
        expect(() => assertWasmArtifactsCurrent(root)).not.toThrow();
    });

    it('fetches the engine and names the revisioned path when only that copy is missing', () => {
        const root = createCurrentRoot();
        rmSync(path.join(root, revisionedEnginePath));

        expect(findPrebuiltWasmFilesToFetch(root).map((file) => file.revisionedPublicRelativePath)).toEqual([revisionedEnginePath]);
        expect(() => assertWasmArtifactsCurrent(root)).toThrow(`not the pinned download: ${revisionedEnginePath}.`);
    });
});
