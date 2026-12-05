import {mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {describe, expect, it} from 'vitest';
import {PDF_IMAGE_COMBINE_HOST_ABI_VERSION} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {loadStagedWasmFixture} from '../stagedWasmFixture';

const HOST_WASM = 'resources/wasm/evb-pdf-image-combine-host.wasm';

// Inputs: the canonical staged browser and desktop Combine WASM and their receipt.
describe('PDF image combine WASM artifacts', () => {
    it('keeps browser artifact zero-import while exposing host-I/O ABI on host artifact', () => {
        const browserMod = loadStagedWasmFixture('public/wasm/evb-pdf-image-combine.wasm').module;
        expect(WebAssembly.Module.imports(browserMod)).toEqual([]);
        const browserInstance = new WebAssembly.Instance(browserMod);
        expect(typeof browserInstance.exports.evb_pdf_image_combine_build_pdf).toBe('function');

        const desktopHost = loadStagedWasmFixture(HOST_WASM);
        const browserHost = loadStagedWasmFixture('public/wasm/evb-pdf-image-combine-host.wasm');
        expect(readFileSync(browserHost.path).equals(readFileSync(desktopHost.path))).toBe(true);
        const {module: wasmModule} = desktopHost;
        const hostImports = WebAssembly.Module.imports(wasmModule);
        expect(hostImports.every((entry) => entry.module === 'evb_host')).toBe(true);
        expect(hostImports.map((entry) => entry.name).sort()).toEqual([
            'evb_host_input_close',
            'evb_host_input_len',
            'evb_host_input_open',
            'evb_host_input_read',
            'evb_host_last_error',
            'evb_host_progress',
            'evb_host_sink_write',
            'evb_host_sink_zero_fill',
        ]);
        const hostExports = new Set(WebAssembly.Module.exports(wasmModule).map((entry) => entry.name));
        expect(hostExports.has('evb_pdf_image_combine_host_abi_version')).toBe(true);
        expect(hostExports.has('evb_pdf_image_combine_build_pdf_host')).toBe(true);
        expect(PDF_IMAGE_COMBINE_HOST_ABI_VERSION).toBe(1);
    });

    it('reuses the staged module and rejects missing or changed bytes with staging instructions', () => {
        const fixture = loadStagedWasmFixture(HOST_WASM);
        expect(loadStagedWasmFixture(HOST_WASM).module).toBe(fixture.module);

        const directory = mkdtempSync(join(tmpdir(), 'evb-wasm-stage-contract-'));
        const testArtifactPath = join(directory, 'test-host.wasm');
        try {
            expect(() => loadStagedWasmFixture(HOST_WASM, {testArtifactPath})).toThrow(
                /ENOENT.*node scripts\/ensure-wasm-artifacts\.mjs/isu,
            );

            // Append an inert custom section named x. The bytes still compile and carry
            // all the original exports, so only byte-integrity validation catches the change.
            const changedBytes = Buffer.concat([readFileSync(fixture.path), Buffer.from([0, 2, 1, 0x78])]);
            expect(WebAssembly.validate(changedBytes)).toBe(true);
            writeFileSync(testArtifactPath, changedBytes);
            expect(() => loadStagedWasmFixture(HOST_WASM, {testArtifactPath})).toThrow(
                /SHA-256 mismatch.*node scripts\/ensure-wasm-artifacts\.mjs/isu,
            );
        } finally {
            rmSync(directory, {recursive: true, force: true});
        }
    });
});
