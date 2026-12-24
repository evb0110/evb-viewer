import { describe, expect, it } from 'vitest';
import { MAX_DOCUMENT_ALLOCATION_BYTES, assertDocumentAllocationSize, FILE_STAT_RESULT_SCHEMA } from '@contracts/electronApiDocuments';
import { decodeHostEnvironmentSnapshot } from '@contracts/hostPlatformFeature';
import { decodeWindowTabsAction } from '@contracts/windowTabsValidation';
import * as v from 'valibot';

describe('trusted IPC payload decoders', () => {
    it('rejects malformed file sizes and oversized allocation requests', () => {
        for (const value of [{ size: '42' }, { size: -1 }, { size: Number.MAX_SAFE_INTEGER + 1 }]) {
            expect(v.safeParse(FILE_STAT_RESULT_SCHEMA, value, { abortEarly: true }).success, JSON.stringify(value)).toBe(false);
        }
        expect(() => assertDocumentAllocationSize(MAX_DOCUMENT_ALLOCATION_BYTES + 1)).toThrow(
            `no greater than ${MAX_DOCUMENT_ALLOCATION_BYTES} bytes`,
        );
    });

    it('rejects unsupported host platforms and out-of-range scale factors', () => {
        expect(
            decodeHostEnvironmentSnapshot({
                platform: 'freebsd',
                osScaleFactor: 1,
            }),
        ).toBeNull();
        expect(
            decodeHostEnvironmentSnapshot({
                platform: 'darwin',
                osScaleFactor: 9,
            }),
        ).toBeNull();
    });

    it('validates every nested window-tab action variant', () => {
        expect(
            decodeWindowTabsAction({
                kind: 'move-tab-to-window',
                targetWindowId: 2,
                tabId: ' tab-1 ',
            }),
        ).toEqual({
            kind: 'move-tab-to-window',
            targetWindowId: 2,
            tabId: 'tab-1',
        });
        expect(
            decodeWindowTabsAction({
                kind: 'merge-window-into',
                targetWindowId: -1,
            }),
        ).toBeNull();
        expect(
            decodeWindowTabsAction({
                kind: 'close-tab',
                tabId: '  ',
            }),
        ).toBeNull();
        expect(
            decodeWindowTabsAction({
                kind: 'close-tab',
                tabId: 't'.repeat(513),
            }),
        ).toBeNull();
        expect(decodeWindowTabsAction({ kind: 'future-action' })).toBeNull();
    });
});
