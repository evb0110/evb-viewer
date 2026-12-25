// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { createJobId } from '@contracts/shared';
import type { IScanCleanupOptions, TScanCleanupStartResult } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { startScanCleanup } from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';

const { startMock } = vi.hoisted(() => ({ startMock: vi.fn() }));
vi.mock('@app/utils/getScanCleanupCapability', () => ({ getScanCleanupCapability: () => ({ start: startMock }) }));

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'ink',
    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};

describe('Scan Cleanup start ownership', () => {
    it('only reuses a pending start for the same owner, document and revision', async () => {
        const deferred = Promise.withResolvers<TScanCleanupStartResult>();
        startMock.mockReturnValue(deferred.promise);
        const request = { sourcePdfPath: requireDocumentRef('/one.pdf'), ownerId: 'one', documentRevision: 'old', options };
        const first = startScanCleanup(request);
        const repeated = startScanCleanup(request);
        const foreign = startScanCleanup({ ...request, ownerId: 'two' });
        const revised = startScanCleanup({ ...request, documentRevision: 'new' });
        const changedDocument = startScanCleanup({ ...request, sourcePdfPath: requireDocumentRef('/two.pdf') });
        deferred.resolve({ started: false, jobId: createJobId('scan-cleanup'), errorCode: 'internal', error: 'synthetic refusal' });
        expect(await first).toEqual(await repeated);
        for (const result of [foreign, revised, changedDocument]) {
            expect(await result).toMatchObject({ started: false, fallback: 'already-running' });
        }
        expect(startMock).toHaveBeenCalledTimes(1);
    });
});
