import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { WorkerOptions } from 'node:worker_threads';
import {
    decodeHostBuildPdfResponse,
    decodeHostConvertImageResponse,
    decodeHostNetpbmProbeResponse,
    parseHostBuildPdfResponseJson,
    parseHostConvertImageResponseJson,
    parseHostNetpbmProbeResponseJson,
} from '@contracts/pdfImageCombineHostAbi';
import {
    runPdfImageCombineHostConvertImageInWorker,
    runPdfImageCombineHostInWorker,
    runPdfImageCombineHostProbeNetpbmInWorker,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const build = {
    pageCount: 2,
    processedSpecs: 2,
    bytesWritten: 4_294_967_300,
    peakOpenFds: 1,
    peakInFlightBytes: 400,
    exclusiveAdmissions: 0,
};
const convert = { width: 1, height: 1, channels: 3, bytesWritten: 128 };
const probe = {
    magic: 'P6',
    width: 1,
    height: 1,
    dataOffset: 11,
    nonWhiteRatio: 1,
    darkRatio: 0,
    colorRatio: 1,
    maxDarkRunRatio: 0,
    minChannel: 16,
    maxChannel: 128,
    blackRatio: 0,
    maxBlackRunRatio: 0,
    dominantColor: [16, 128, 48],
};

describe('image-combine host receipt codecs', () => {
    it('decodes Rust-shaped receipts, including byte counts above 4 GiB', () => {
        expect(parseHostBuildPdfResponseJson(JSON.stringify(build))).toEqual(build);
        expect(parseHostConvertImageResponseJson(JSON.stringify(convert))).toEqual(convert);
        expect(parseHostNetpbmProbeResponseJson(JSON.stringify(probe))).toEqual(probe);
        expect(decodeHostConvertImageResponse({ ...convert, channels: 4 }).channels).toBe(4);
    });

    it.each([
        {},
        { ...build, processedSpecs: '2' },
        { ...build, pageCount: -1 },
        { ...build, peakOpenFds: 1.5 },
        { ...build, bytesWritten: Number.MAX_SAFE_INTEGER + 1 },
        { ...build, peakInFlightBytes: Infinity },
        { ...build, unexpected: true },
    ])('rejects an invalid build receipt (%j)', (value) => {
        expect(() => decodeHostBuildPdfResponse(value)).toThrow();
    });

    it.each([
        {},
        { ...convert, width: '1' },
        { ...convert, height: 0 },
        { ...convert, channels: 2 },
        { ...convert, bytesWritten: -1 },
        { ...convert, bytesWritten: Number.MAX_SAFE_INTEGER + 1 },
    ])('rejects an invalid conversion receipt (%j)', (value) => {
        expect(() => decodeHostConvertImageResponse(value)).toThrow();
    });

    it.each([
        {},
        { ...probe, magic: 'P3' },
        { ...probe, dataOffset: Number.MAX_SAFE_INTEGER + 1 },
        { ...probe, maxChannel: 256 },
        { ...probe, blackRatio: -0.5 },
        { ...probe, colorRatio: Infinity },
        { ...probe, dominantColor: [16, 128] },
        { ...probe, dominantColor: [16, 128, 48, 12] },
    ])('rejects an invalid Netpbm probe receipt (%j)', (value) => {
        expect(() => decodeHostNetpbmProbeResponse(value)).toThrow();
    });

    it.each([parseHostBuildPdfResponseJson, parseHostConvertImageResponseJson, parseHostNetpbmProbeResponseJson])(
        '%s rejects invalid JSON',
        (parse) => {
            expect(() => parse('{')).toThrow(SyntaxError);
        },
    );
});

const { terminalMessage } = vi.hoisted(() => ({ terminalMessage: vi.fn<() => unknown>() }));

vi.mock('node:worker_threads', async (importOriginal) => {
    const { Worker } = await importOriginal<typeof import('node:worker_threads')>();
    return {
        Worker: class extends Worker {
            constructor(_script: string, options: WorkerOptions) {
                super(
                    `
                    const {parentPort, workerData} = require('node:worker_threads');
                    const {writeFileSync} = require('node:fs');
                    if (workerData.stagedOutputPath) {
                        writeFileSync(workerData.stagedOutputPath, 'staged output');
                    }
                    parentPort.postMessage(workerData.terminalMessage);
                    parentPort.once('message', () => parentPort.close());
                    `,
                    { ...options, eval: true, workerData: { ...options.workerData, terminalMessage: terminalMessage() } },
                );
            }
        },
    };
});

describe('single-worker host image-combine publication', () => {
    // The loader verifies these bytes. The synthetic worker supplies the terminal message.
    const wasmBytes = Uint8Array.of(0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00);
    beforeEach(() => {
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', { 'pdf-image-combine-host': createHash('sha256').update(wasmBytes).digest('hex') });
    });
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    const metrics = { wasmLinearMemoryHighWaterBytes: 65_536, wasmLinearMemoryEndBytes: 65_536, elapsedMs: 1 };

    it.each([
        { name: 'malformed build receipt', result: { bytesWritten: 13 }, matches: /invalid image-combine worker receipt/i },
        { name: 'mismatched build size', result: build, matches: /13 bytes, but the engine reported 4294967300/iu },
        { name: 'mismatched conversion size', result: convert, matches: /13 bytes, but the engine reported 128/iu },
        {
            name: 'malformed native error',
            envelope: { code: 'unknown', message: 'invalid error' },
            matches: /invalid image-combine worker receipt/i,
        },
    ])('preserves the destination and removes the staged file after a $name', async ({ name, result, envelope, matches }) => {
        const directory = mkdtempSync(join(tmpdir(), 'image-combine-receipt-'));
        try {
            const wasmPath = join(directory, 'host.wasm');
            const inputPath = join(directory, 'input.pgm');
            const outputPath = join(directory, 'output');
            const stagedOutputPath = join(directory, 'staged');
            writeFileSync(wasmPath, wasmBytes);
            writeFileSync(outputPath, 'previous output');
            terminalMessage.mockReturnValue(envelope ? { type: 'error', envelope } : { type: 'staged', result, metrics });
            const options = { wasmPath, outputPath, stagedOutputPath };

            const run =
                name === 'mismatched conversion size'
                    ? runPdfImageCombineHostConvertImageInWorker({ ...options, format: 'png', inputPath })
                    : runPdfImageCombineHostInWorker({ ...options, inputPaths: [inputPath], maxWorkers: 1 });
            await expect(run).rejects.toMatchObject({ code: 'native-failure', message: expect.stringMatching(matches) });
            expect(readFileSync(outputPath, 'utf8')).toBe('previous output');
            expect(existsSync(stagedOutputPath)).toBe(false);
        } finally {
            rmSync(directory, { recursive: true, force: true });
        }
    });

    it('rejects a malformed probe receipt from the worker', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'image-combine-probe-receipt-'));
        try {
            const wasmPath = join(directory, 'host.wasm');
            writeFileSync(wasmPath, wasmBytes);
            terminalMessage.mockReturnValue({ type: 'staged', result: { ...probe, dominantColor: [16, 128] } });
            await expect(
                runPdfImageCombineHostProbeNetpbmInWorker({ wasmPath, inputPath: join(directory, 'input.pgm') }),
            ).rejects.toMatchObject({
                code: 'native-failure',
                message: expect.stringMatching(/invalid image-combine worker receipt/i),
            });
        } finally {
            rmSync(directory, { recursive: true, force: true });
        }
    });
});
