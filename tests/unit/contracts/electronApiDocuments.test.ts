import { describe, expect, it, vi } from 'vitest';
import { OPEN_BATCH_PROGRESS_SCHEMA, PDF_OPTIMIZE_PROGRESS_SCHEMA } from '@contracts/electronApiDocuments';
import { PDF_IMAGE_COMBINE_PROGRESS_SCHEMA } from '@contracts/pdfImageCombineProgress';
import { DOCUMENT_FILES_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import { createPlatformFeaturePreloadClient } from '@electron/preload/ipcClient';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import { requireLeaseId } from '@contracts/shared';
import * as v from 'valibot';

describe('progress event payload schemas', () => {
    const optimizePayload = {
        requestId: 'optimize-7',
        preset: 'balancedScanned',
        phase: 'rendering',
        processed: 3,
        total: 12,
        percent: 25,
    };
    const openBatchPayload = {
        operation: 'page-insert',
        requestId: 'open-9',
        processed: 2,
        total: 4,
        percent: 50,
        elapsedMs: 120,
        estimatedRemainingMs: null,
    };

    it.each([
        {
            ...optimizePayload,
            percent: Number.NaN,
        },
        {
            ...optimizePayload,
            requestId: 7,
        },
        'progress',
    ])('rejects malformed optimize progress %#', (payload) => {
        expect(v.safeParse(PDF_OPTIMIZE_PROGRESS_SCHEMA, payload, { abortEarly: true }).success).toBe(false);
    });

    it.each([
        {
            ...openBatchPayload,
            total: Number.NaN,
        },
        {
            ...openBatchPayload,
            operation: 'document-close',
        },
    ])('rejects malformed open-batch progress %#', (payload) => {
        expect(v.safeParse(OPEN_BATCH_PROGRESS_SCHEMA, payload, { abortEarly: true }).success).toBe(false);
    });

    // One `evb-pdf-image-combine --json-progress` line.
    const combineLine = {
        type: 'progress',
        processed: 1,
        total: 4,
        percent: 25,
        elapsedMs: 30,
    };

    it('reads the image combiner estimate, and a missing one as unknown', () => {
        expect(
            v.parse(PDF_IMAGE_COMBINE_PROGRESS_SCHEMA, {
                ...combineLine,
                estimatedRemainingMs: 90,
            }),
        ).toMatchObject({ estimatedRemainingMs: 90 });
        expect(v.parse(PDF_IMAGE_COMBINE_PROGRESS_SCHEMA, combineLine)).toMatchObject({ estimatedRemainingMs: null });
    });

    it.each([[{ processed: Infinity }], [{ percent: 101 }]])('rejects an image combiner progress line with %j', (bad) => {
        expect(
            v.safeParse(PDF_IMAGE_COMBINE_PROGRESS_SCHEMA, {
                ...combineLine,
                ...bad,
            }).success,
        ).toBe(false);
    });
});

describe('document save revision through preload', () => {
    it.each(['structured', 'native'] as const)('retains the %s commit identity through the existing binding', async (path) => {
        const working = requireDocumentRef('/tmp/receipt.pdf');
        const documentRevision = {
            version: 1 as const,
            documentRef: working,
            authority: 'electron-working-copy' as const,
            token: requireDocumentRevisionToken('rev-own-save'),
            contentRevision: 2,
            mintedAt: requireEpochMs(2),
        };
        const response =
            path === 'structured'
                ? {
                      ok: true,
                      externalWriteCommitted: true,
                      workingCopyRefreshed: true,
                      documentRevision,
                  }
                : {
                      applied: true,
                      validation: null,
                      documentRevision,
                  };
        const channel =
            path === 'structured'
                ? DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.saveFileStructured
                : DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.commitStagedPdfNativeMutations;
        const client = createPlatformFeaturePreloadClient(
            {
                invoke: vi.fn(async () => DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[channel].decodeResult(response)),
                on: vi.fn(),
                removeListener: vi.fn(),
                send: vi.fn(),
            },
            DOCUMENT_FILES_PLATFORM_FEATURE,
            { savePdfData: vi.fn() },
        );
        const options = { expectedDocumentRevisionToken: requireDocumentRevisionToken('rev-before') };
        const result =
            path === 'structured'
                ? await client.saveFileStructured(working, options)
                : await client.commitStagedPdfNativeMutations!(
                      working,
                      {
                          receiptVersion: 2,
                          artifactKind: 'pdf',
                          path: requireDocumentRef('/tmp/staged.pdf'),
                          size: 4,
                          leaseId: requireLeaseId('receipt-lease'),
                          revision: null,
                          fileIdentity: {
                              platform: 'posix',
                              deviceId: '1',
                              inode: '2',
                          },
                          validations: {
                              structureCheck: false,
                              tailCheck: true,
                              semanticCheck: false,
                              fsynced: true,
                          },
                      },
                      options,
                  );
        expect(result).toMatchObject({ documentRevision });
    });
});
