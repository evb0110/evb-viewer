import {describe, expect, it} from 'vitest';
import {readFileSync} from 'fs';
import {decodeNativeScanCleanupEnvelope, parseNativeScanCleanupStderr} from '@electron/features/scan-cleanup/native/protocolCodec';

describe('scan-cleanup native protocol codec', () => {
    it('does not classify an earlier diagnostic as the native error envelope', () => {
        expect(
            parseNativeScanCleanupStderr(
                [
                    JSON.stringify({
                        code: 'too-large',
                        message: 'diagnostic',
                    }),
                    'third-party failure',
                ].join('\n'),
            ),
        ).toBeNull();

        expect(
            parseNativeScanCleanupStderr(
                [
                    'third-party diagnostic',
                    JSON.stringify({
                        code: 'invalid-request',
                        message: 'native failure',
                    }),
                ].join('\n'),
            ),
        ).toEqual({
            code: 'invalid-request',
            message: 'native failure',
        });
    });

    it('rejects progress confidence outside the unit interval and negative cutter positions', () => {
        const progress = {
            stage: 'page-analyzed',
            completedPages: 1,
            totalPages: 2,
            pageNumber: 2,
            classification: 'single-uncut-page',
        };
        for (const confidence of [-0.1, 1.1]) {
            expect(() =>
                decodeNativeScanCleanupEnvelope(
                    JSON.stringify({
                        version: 3,
                        type: 'progress',
                        progress: {
                            ...progress,
                            confidence,
                        },
                    }),
                ),
            ).toThrow('progress confidence');
        }
        for (const cutterXPx of [-1, Number.MAX_SAFE_INTEGER + 1]) {
            expect(() =>
                decodeNativeScanCleanupEnvelope(
                    JSON.stringify({
                        version: 3,
                        type: 'progress',
                        progress: {
                            ...progress,
                            cutterXPx,
                        },
                    }),
                ),
            ).toThrow('progress cutter');
        }
    });

    it('rejects malformed auto output-mode recommendations', () => {
        expect(() =>
            decodeNativeScanCleanupEnvelope(
                JSON.stringify({
                    version: 3,
                    type: 'progress',
                    progress: {
                        stage: 'page-complete',
                        completedPages: 1,
                        totalPages: 1,
                        pageNumber: 1,
                        classification: 'single-uncut-page',
                        confidence: 0.9,
                        recommendedOutputMode: 'auto',
                        recommendedOutputModeConfidence: 0.9,
                    },
                }),
            ),
        ).toThrow('recommended output mode');

        expect(() =>
            decodeNativeScanCleanupEnvelope(
                JSON.stringify({
                    version: 3,
                    type: 'progress',
                    progress: {
                        stage: 'page-complete',
                        completedPages: 1,
                        totalPages: 1,
                        pageNumber: 1,
                        classification: 'single-uncut-page',
                        confidence: 0.9,
                        recommendedOutputMode: 'bw',
                        recommendedOutputModeConfidence: 1.1,
                    },
                }),
            ),
        ).toThrow('output mode confidence');

        expect(() =>
            decodeNativeScanCleanupEnvelope(
                JSON.stringify({
                    version: 3,
                    type: 'progress',
                    progress: {
                        stage: 'page-complete',
                        completedPages: 1,
                        totalPages: 1,
                        pageNumber: 1,
                        classification: 'single-uncut-page',
                        confidence: 0.9,
                        recommendedOutputMode: 'bw',
                        recommendedOutputModeConfidence: 0.9,
                        recommendedOutputModeReason: 'empty',
                    },
                }),
            ),
        ).toThrow('recommendation reason');
    });

    it('decodes the staged-input lease frames the sidecar emits for a bounded window', () => {
        const golden = readFileSync('native/scan-cleanup/tests/fixtures/protocol/staged-input-lease-progress-v3.json', 'utf8');
        expect(decodeNativeScanCleanupEnvelope(golden)).toEqual({
            version: 3,
            type: 'progress',
            progress: {
                stage: 'page-input-required',
                completedPages: 0,
                totalPages: 148,
                pageNumber: 147,
            },
        });

        expect(
            decodeNativeScanCleanupEnvelope(
                JSON.stringify({
                    version: 3,
                    type: 'progress',
                    progress: {
                        stage: 'page-input-released',
                        completedPages: 0,
                        totalPages: 148,
                        pageNumber: 147,
                    },
                }),
            ),
        ).toMatchObject({
            progress: {
                stage: 'page-input-released',
                pageNumber: 147,
            },
        });

        // A lease is about one page, so a frame without page identity is not a
        // lease the producer could answer. Both ends of the lease say which
        // page they mean, or the producer would not know which slot to free.
        for (const stage of ['page-input-required', 'page-input-released']) {
            expect(() =>
                decodeNativeScanCleanupEnvelope(
                    JSON.stringify({
                        version: 3,
                        type: 'progress',
                        progress: {
                            stage,
                            completedPages: 0,
                            totalPages: 148,
                        },
                    }),
                ),
            ).toThrow('page number');
        }
    });

    it('rejects page numbers beyond the bounded batch', () => {
        expect(() =>
            decodeNativeScanCleanupEnvelope(
                JSON.stringify({
                    version: 3,
                    type: 'progress',
                    progress: {
                        stage: 'page-input-required',
                        completedPages: 0,
                        totalPages: 1_024,
                        pageNumber: 1_025,
                    },
                }),
            ),
        ).toThrow('page number');
    });

    it('rejects an invalid spread prior without a cutter median', () => {
        expect(() =>
            decodeNativeScanCleanupEnvelope(
                JSON.stringify({
                    version: 3,
                    type: 'progress',
                    progress: {
                        stage: 'page-complete',
                        completedPages: 1,
                        totalPages: 1,
                        pageNumber: 1,
                        classification: 'two-page-spread',
                        confidence: 0.9,
                        documentPrior: {
                            dominantLayout: 'two-page-spread',
                            cutterRatioMedian: null,
                            clusterDims: {
                                widthPx: 1200,
                                heightPx: 871,
                            },
                            agreementStrength: 0.8,
                        },
                    },
                }),
            ),
        ).toThrow('document prior');
    });
});
