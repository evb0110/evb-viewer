import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TOcrModelCode } from '@contracts/ocrLanguages';
import { createEpochMs } from '@contracts/timestamps';

const mocks = vi.hoisted(() => ({
    runDesktopEngine: vi.fn(),
}));

vi.mock('@electron/engine', () => ({
    withDesktopEngine: (use: (run: typeof mocks.runDesktopEngine) => Promise<unknown>) => use(mocks.runDesktopEngine),
}));

const { runOcrJob } = await import('@electron/features/ocr/pipeline/runOcrJob');

const REVISION_TOKEN = parseDocumentRevisionToken('drt1:desktop:doc:1')!;

describe('desktop runOcrJob over evb-engine', () => {
    let root: string;
    let sourcePdfPath: string;
    let tessdataPath: string;
    let tempDir: string;

    beforeEach(async () => {
        vi.clearAllMocks();
        root = await mkdtemp(join(tmpdir(), 'evb-ocr-run-job-'));
        sourcePdfPath = join(root, 'source.pdf');
        tessdataPath = join(root, 'tessdata');
        tempDir = join(root, 'temp');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%%EOF\n');
    });

    afterEach(async () => {
        await rm(root, { recursive: true, force: true });
    });

    function createJob(overrides: Partial<Parameters<typeof runOcrJob>[0]> = {}): Parameters<typeof runOcrJob>[0] {
        return {
            jobId: 'ocr-job-1',
            sourcePdfPath,
            documentRevision: {
                version: 1,
                documentRef: requireDocumentRef(sourcePdfPath),
                authority: 'electron-working-copy',
                token: REVISION_TOKEN,
                contentRevision: 1,
                mintedAt: createEpochMs(1),
            },
            pages: { kind: 'all', pageCount: 2, languages: ['eng'] },
            options: { qualityProfile: 'balanced', preprocessingMode: 'off' },
            paths: { tessdataPath, tempDir },
            signal: new AbortController().signal,
            publish: vi.fn(),
            log: vi.fn(),
            prepareLanguageModels: vi.fn(async () => undefined),
            prepareEarlyPrintModels: vi.fn(async () => undefined),
            ...overrides,
        };
    }

    function createPreflightResult(
        neededModels: string[],
        optionalModels: string[] = [],
        overrides: Partial<{
            outcome: 'selected' | 'no-pages-to-process' | 'no-text-recognized' | 'failed';
            pageCount: number;
            requestedPages: number;
            errors: string[];
            diagnostics: Array<{ code: string; severity: 'info' | 'warning'; message: string; pageNumber?: number }>;
            omittedCount: number;
        }> = {},
    ) {
        return {
            output: null,
            report: {
                outcome: overrides.outcome ?? 'selected',
                pageCount: overrides.pageCount ?? 2,
                requestedPages: overrides.requestedPages ?? 2,
                recognizedPages: 0,
                neededModels,
                optionalModels,
                errors: overrides.errors ?? [],
                diagnostics: overrides.diagnostics ?? [],
                omittedCount: overrides.omittedCount ?? 0,
            },
        };
    }

    it('passes [sourcePdf, ...actualStoreModelPaths] including sublanguages and eligible optional early-print models, stages ocr-*.pdf, and forwards progress', async () => {
        const expectedBytes = Buffer.from('%PDF-1.7\nsearchable\n%%EOF\n');
        const expectedSha = createHash('sha256').update(expectedBytes).digest('hex');
        const publish = vi.fn();

        mocks.runDesktopEngine
            .mockResolvedValueOnce(createPreflightResult(['lat'], ['ita_old', 'fra', 'lat_dictionary']))
            .mockImplementationOnce(
                async (
                    job: { kind: string; options: Record<string, unknown> },
                    inputs: readonly string[],
                    options: { outputPath?: string; scratch?: string; onProgress?: (completed: number, total: number) => void },
                ) => {
                    expect(job).toEqual({
                        kind: 'ocr',
                        options: {
                            pages: { kind: 'all', pageCount: 2, languages: ['lat'] },
                            models: ['lat', 'ita_old', 'fra', 'lat_dictionary'],
                            qualityProfile: 'accurate',
                            preprocessingMode: 'clean',
                            supersessionPolicy: 'replace-all',
                            replaceAllAcknowledged: true,
                        },
                    });
                    expect(inputs).toEqual([
                        sourcePdfPath,
                        join(tessdataPath, 'lat.traineddata'),
                        join(tessdataPath, 'ita_old.traineddata'),
                        join(tessdataPath, 'fra.traineddata'),
                        join(tessdataPath, 'lat_dictionary.traineddata'),
                    ]);
                    expect(basename(options.outputPath!)).toMatch(/^ocr-.*\.pdf$/u);
                    expect(options.scratch).toContain('engine-checkpoints');
                    options.onProgress?.(1, 2);
                    options.onProgress?.(2, 2);
                    await writeFile(options.outputPath!, expectedBytes);
                    return {
                        output: options.outputPath!,
                        report: {
                            outcome: 'written',
                            pageCount: 2,
                            requestedPages: 2,
                            recognizedPages: 2,
                            neededModels: ['lat'],
                            optionalModels: ['ita_old', 'fra', 'lat_dictionary'],
                            errors: [],
                            diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
                            omittedCount: 0,
                        },
                    };
                },
            );

        const result = await runOcrJob(
            createJob({
                pages: { kind: 'all', pageCount: 2, languages: ['lat'] },
                options: {
                    qualityProfile: 'accurate',
                    preprocessingMode: 'clean',
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                },
                publish,
            }),
        );

        expect(result).toMatchObject({
            success: true,
            sourceDocumentRevisionToken: REVISION_TOKEN,
            resultSha256: expectedSha,
            requiresCleanupAck: true,
            errors: [],
            diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
        });
        expect(result.success && existsSync(result.pdfPath)).toBe(true);
        expect(publish).toHaveBeenCalledWith(expect.objectContaining({ phase: 'model-prep' }));
        expect(publish).toHaveBeenCalledWith(
            expect.objectContaining({ phase: 'processing', processedCount: 1, totalPages: 2, phaseProgress: 50 }),
        );
        expect(publish).toHaveBeenCalledWith(
            expect.objectContaining({ phase: 'processing', processedCount: 2, totalPages: 2, phaseProgress: 100 }),
        );
        expect(publish).toHaveBeenCalledWith(expect.objectContaining({ phase: 'indexing', phaseProgress: 100 }));
    });

    it('includes Greek sublanguage grc and skips early-print optional models for non-Latin selections', async () => {
        mocks.runDesktopEngine
            .mockResolvedValueOnce(createPreflightResult(['ell'], [], { pageCount: 1, requestedPages: 1 }))
            .mockImplementationOnce(async (job, inputs, options: { outputPath?: string }) => {
                expect(job.options.models).toEqual(['ell', 'grc']);
                expect(inputs).toEqual([sourcePdfPath, join(tessdataPath, 'ell.traineddata'), join(tessdataPath, 'grc.traineddata')]);
                await writeFile(options.outputPath!, '%PDF-1.7\n');
                return {
                    output: options.outputPath!,
                    report: {
                        outcome: 'written',
                        pageCount: 1,
                        requestedPages: 1,
                        recognizedPages: 1,
                        neededModels: ['ell', 'grc'],
                        optionalModels: [],
                        errors: [],
                        diagnostics: [],
                        omittedCount: 0,
                        resultSha256: 'a'.repeat(64),
                    },
                };
            });

        const prepareEarlyPrintModels = vi.fn(async () => undefined);
        const result = await runOcrJob(
            createJob({
                pages: [{ pageNumber: requirePageNumber(1), languages: ['ell'] }],
                prepareEarlyPrintModels,
            }),
        );

        expect(prepareEarlyPrintModels).not.toHaveBeenCalled();
        expect(result).toMatchObject({ success: true, resultSha256: 'a'.repeat(64) });
    });

    it('isolates optional early-print model download failures per model code so sibling optional models still reach the engine', async () => {
        const log = vi.fn();
        const prepareEarlyPrintModels = vi.fn(async (codes: readonly TOcrModelCode[]) => {
            if (codes.includes('lat_dictionary')) {
                throw new Error('offline');
            }
        });
        mocks.runDesktopEngine
            .mockResolvedValueOnce(
                createPreflightResult(['lat'], ['ita_old', 'fra', 'lat_dictionary'], { pageCount: 1, requestedPages: 1 }),
            )
            .mockImplementationOnce(async (job, inputs, options: { outputPath?: string }) => {
                expect(job.options.models).toEqual(['lat', 'ita_old', 'fra']);
                expect(inputs).toEqual([
                    sourcePdfPath,
                    join(tessdataPath, 'lat.traineddata'),
                    join(tessdataPath, 'ita_old.traineddata'),
                    join(tessdataPath, 'fra.traineddata'),
                ]);
                await writeFile(options.outputPath!, '%PDF-1.7\n');
                return {
                    output: options.outputPath!,
                    report: {
                        outcome: 'written',
                        pageCount: 1,
                        requestedPages: 1,
                        recognizedPages: 1,
                        neededModels: ['lat'],
                        optionalModels: ['ita_old', 'fra'],
                        errors: [],
                        diagnostics: [],
                        omittedCount: 0,
                        resultSha256: 'b'.repeat(64),
                    },
                };
            });

        const result = await runOcrJob(
            createJob({
                pages: [{ pageNumber: requirePageNumber(1), languages: ['lat'] }],
                prepareEarlyPrintModels,
                log,
            }),
        );

        expect(result).toMatchObject({ success: true, resultSha256: 'b'.repeat(64) });
        expect(log).toHaveBeenCalledWith('warn', expect.stringContaining('Optional early-print OCR model unavailable'), {
            code: 'lat_dictionary',
            error: 'offline',
        });
    });

    it('returns no-pages-to-process from model-free preflight without installing models or emitting model-prep', async () => {
        mocks.runDesktopEngine.mockResolvedValueOnce(
            createPreflightResult([], [], {
                outcome: 'no-pages-to-process',
                pageCount: 1,
                requestedPages: 1,
                diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
            }),
        );
        const prepareLanguageModels = vi.fn(async () => {
            throw new Error('offline');
        });
        const prepareEarlyPrintModels = vi.fn(async () => {
            throw new Error('offline');
        });
        const publish = vi.fn();

        const result = await runOcrJob(
            createJob({
                pages: { kind: 'all', pageCount: 1, languages: ['eng'] },
                options: { supersessionPolicy: 'missing-only' },
                prepareLanguageModels,
                prepareEarlyPrintModels,
                publish,
            }),
        );

        expect(result).toEqual({
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
        });
        expect(mocks.runDesktopEngine).toHaveBeenCalledTimes(1);
        expect(mocks.runDesktopEngine.mock.calls[0]?.[0]).toMatchObject({ kind: 'ocr', options: { selectOnly: true, models: [] } });
        expect(prepareLanguageModels).not.toHaveBeenCalled();
        expect(prepareEarlyPrintModels).not.toHaveBeenCalled();
        expect(publish).not.toHaveBeenCalledWith(expect.objectContaining({ phase: 'model-prep' }));
    });

    it('installs only models required by pages selected in preflight on a mixed selection', async () => {
        const prepareLanguageModels = vi.fn(async (languages: readonly string[]) => {
            if (languages.includes('eng')) {
                throw new Error('eng unavailable offline');
            }
        });
        mocks.runDesktopEngine
            .mockResolvedValueOnce(
                createPreflightResult(['deu'], [], {
                    pageCount: 2,
                    requestedPages: 2,
                    diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'page 1 skipped', pageNumber: 1 }],
                }),
            )
            .mockImplementationOnce(async (job, inputs, options: { outputPath?: string }) => {
                expect(job.options.models).toEqual(['deu']);
                expect(inputs).toEqual([sourcePdfPath, join(tessdataPath, 'deu.traineddata')]);
                await writeFile(options.outputPath!, '%PDF-1.7\n');
                return {
                    output: options.outputPath!,
                    report: {
                        outcome: 'written',
                        pageCount: 2,
                        requestedPages: 2,
                        recognizedPages: 1,
                        neededModels: ['deu'],
                        optionalModels: [],
                        errors: [],
                        diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'page 1 skipped', pageNumber: 1 }],
                        omittedCount: 0,
                        resultSha256: 'd'.repeat(64),
                    },
                };
            });

        const result = await runOcrJob(
            createJob({
                pages: [
                    { pageNumber: requirePageNumber(1), languages: ['eng'] },
                    { pageNumber: requirePageNumber(2), languages: ['deu'] },
                ],
                options: { supersessionPolicy: 'missing-only' },
                prepareLanguageModels,
            }),
        );

        expect(result).toMatchObject({ success: true, resultSha256: 'd'.repeat(64) });
        expect(prepareLanguageModels).toHaveBeenCalledOnce();
        expect(prepareLanguageModels).toHaveBeenCalledWith(['deu'], expect.any(AbortSignal));
    });

    it('maps no-pages-to-process, no-text-recognized, and failed outcomes cleanly without leaking output files', async () => {
        mocks.runDesktopEngine
            .mockResolvedValueOnce(
                createPreflightResult([], [], {
                    outcome: 'no-pages-to-process',
                    pageCount: 2,
                    requestedPages: 2,
                    diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
                    omittedCount: 1,
                }),
            )
            .mockResolvedValueOnce(createPreflightResult(['eng'], [], { pageCount: 1, requestedPages: 1 }))
            .mockResolvedValueOnce({
                output: null,
                report: {
                    outcome: 'no-text-recognized',
                    pageCount: 1,
                    requestedPages: 1,
                    recognizedPages: 0,
                    neededModels: ['eng'],
                    optionalModels: [],
                    errors: [],
                    diagnostics: [{ code: 'OCR_NO_TEXT_RECOGNIZED', severity: 'warning', message: 'blank', pageNumber: 1 }],
                    omittedCount: 0,
                },
            })
            .mockResolvedValueOnce(createPreflightResult(['eng'], [], { pageCount: 1, requestedPages: 1 }))
            .mockResolvedValueOnce({
                output: null,
                report: {
                    outcome: 'failed',
                    pageCount: 1,
                    requestedPages: 1,
                    recognizedPages: 0,
                    neededModels: ['eng'],
                    optionalModels: [],
                    errors: ['Page 1 failed'],
                    diagnostics: [],
                    omittedCount: 2,
                },
            });

        await expect(runOcrJob(createJob())).resolves.toEqual({
            success: false,
            outcome: 'no-pages-to-process',
            errors: [],
            diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
            omittedCount: 1,
        });
        await expect(runOcrJob(createJob())).resolves.toEqual({
            success: false,
            errors: [],
            diagnostics: [{ code: 'OCR_NO_TEXT_RECOGNIZED', severity: 'warning', message: 'blank', pageNumber: 1 }],
        });
        await expect(runOcrJob(createJob())).resolves.toEqual({
            success: false,
            errors: ['Page 1 failed'],
            omittedCount: 2,
        });
    });

    it('removes staged output when cancellation wins after runDesktopEngine writes it', async () => {
        const controller = new AbortController();
        let stagedPath = '';
        mocks.runDesktopEngine
            .mockResolvedValueOnce(createPreflightResult(['eng'], [], { pageCount: 1, requestedPages: 1 }))
            .mockImplementationOnce(async (_job, _inputs, options: { outputPath?: string }) => {
                stagedPath = options.outputPath!;
                await writeFile(stagedPath, '%PDF-1.7\n');
                controller.abort(new DOMException('OCR canceled', 'AbortError'));
                return {
                    output: stagedPath,
                    report: {
                        outcome: 'written',
                        pageCount: 1,
                        requestedPages: 1,
                        recognizedPages: 1,
                        neededModels: ['eng'],
                        optionalModels: [],
                        errors: [],
                        diagnostics: [],
                        omittedCount: 0,
                        resultSha256: 'c'.repeat(64),
                    },
                };
            });

        await expect(runOcrJob(createJob({ signal: controller.signal }))).rejects.toMatchObject({ name: 'AbortError' });
        expect(existsSync(stagedPath)).toBe(false);
    });
});
