import {existsSync} from 'node:fs';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {createAbortError, isAbortError} from '@contracts/isAbortError';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@contracts/nativeErrors';
import type {TTerminationProofSink} from '@electron/resources/jobBroker';

const native = vi.hoisted(() => ({
    run: undefined as unknown as (options: {signal?: AbortSignal; onTerminationProof?: TTerminationProofSink}) => Promise<unknown>,
}));

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    runNativeToolCommand: (
        _command: string,
        _args: string[],
        options: {signal?: AbortSignal; onTerminationProof?: TTerminationProofSink},
    ) => native.run(options),
}));

const {writeSearchablePdf} = await import('@electron/features/ocr/pipeline/writeSearchablePdf');

async function* checkpoints(dir: string) {
    const pdfPath = join(dir, 'page-1.pdf');
    await writeFile(pdfPath, '%PDF-1.7\n');
    yield {
        pdfPath,
        page: {
            pageNumber: 1,
            languages: ['eng'],
            text: 'Hello',
            wordEdits: [],
            wordGeometry: {rasterWidthPx: 100, rasterHeightPx: 100, words: []},
            diagnostics: [],
        },
    };
}

describe('writeSearchablePdf scratch cleanup', () => {
    let tempDir: string;

    beforeEach(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'ocr-merge-'));
    });

    afterEach(async () => {
        await rm(tempDir, {recursive: true, force: true});
    });

    function write(signal = new AbortController().signal, onInputsRetained?: (exitProof: Promise<boolean>) => void) {
        return writeSearchablePdf({
            pdfPageOpsBinary: '/unused/evb-pdf-page-ops',
            sourcePdfPath: join(tempDir, 'source.pdf'),
            pages: checkpoints(tempDir),
            tempDir,
            sessionId: 'session',
            signal,
            ...(onInputsRetained ? {onInputsRetained} : {}),
        });
    }

    const instructionsPath = () => join(tempDir, 'session-text-layer.json');
    const outputPath = () => join(tempDir, 'session-merged.pdf');

    it('keeps its instructions and output while a canceled page engine is not proven gone, and removes them once it is', async () => {
        const proof = Promise.withResolvers<boolean>();
        native.run = async (options) => {
            options.onTerminationProof?.(proof.promise);
            // The engine started writing before it was told to stop.
            await writeFile(outputPath(), 'partial');
            throw markUnprovenNativeTermination(new Error('canceled'), 'page engine did not confirm exit');
        };

        await expect(write()).rejects.toThrow('canceled');
        expect(existsSync(instructionsPath())).toBe(true);
        expect(existsSync(outputPath())).toBe(true);
        expect(existsSync(join(tempDir, 'page-1.pdf'))).toBe(true);

        proof.resolve(true);
        await vi.waitFor(() => {
            expect(existsSync(instructionsPath())).toBe(false);
            expect(existsSync(outputPath())).toBe(false);
        });
        // The page checkpoint belongs to the job, which resumes from it.
        expect(existsSync(join(tempDir, 'page-1.pdf'))).toBe(true);
    });

    it('keeps the scratch for good when the page engine is never proven gone', async () => {
        native.run = async (options) => {
            options.onTerminationProof?.(Promise.resolve(false));
            await writeFile(outputPath(), 'partial');
            throw markUnprovenNativeTermination(new Error('canceled'), 'page engine did not confirm exit');
        };

        await expect(write()).rejects.toThrow('canceled');
        await new Promise((resolve) => setImmediate(resolve));
        expect(existsSync(instructionsPath())).toBe(true);
        expect(existsSync(outputPath())).toBe(true);
    });

    it('keeps the scratch and reports the inputs retained when the proof settles false before a plain abort rejection', async () => {
        // The worker client settles its proof first and then rejects with the
        // unmarked cancel reason.
        native.run = async (options) => {
            const proof = Promise.resolve(false);
            options.onTerminationProof?.(proof);
            await writeFile(outputPath(), 'partial');
            await proof;
            throw createAbortError('Operation canceled');
        };
        const retained: Promise<boolean>[] = [];

        const error = await write(undefined, (exitProof) => retained.push(exitProof)).catch((caught: unknown) => caught);

        expect(isAbortError(error)).toBe(true);
        expect(getUnprovenNativeTerminationDetail(error)).toBeDefined();
        expect(retained).toHaveLength(1);
        await expect(retained[0]).resolves.toBe(false);
        await new Promise((resolve) => setImmediate(resolve));
        expect(existsSync(instructionsPath())).toBe(true);
        expect(existsSync(outputPath())).toBe(true);
    });

    it('removes its instructions and partial output at once after a proven failure, and keeps only the output on success', async () => {
        native.run = async () => {
            await writeFile(outputPath(), 'partial');
            throw new Error('page engine failed');
        };
        await expect(write()).rejects.toThrow('page engine failed');
        expect(existsSync(instructionsPath())).toBe(false);
        expect(existsSync(outputPath())).toBe(false);

        native.run = async () => {
            await writeFile(outputPath(), '%PDF-1.7 merged');
            return {stdout: '', stderr: ''};
        };
        await expect(write()).resolves.toBe(outputPath());
        expect(existsSync(instructionsPath())).toBe(false);
        expect(existsSync(outputPath())).toBe(true);
    });
});
