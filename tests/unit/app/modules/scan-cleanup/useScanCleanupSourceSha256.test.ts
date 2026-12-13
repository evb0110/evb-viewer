// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/utils/platformDocuments';

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, inject, provide, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import {
    scanCleanupSourceIdentityKey,
    useScanCleanupSourceSha256,
    type IScanCleanupSourceIdentity,
} from '@app/modules/scan-cleanup/composables/useScanCleanupSourceSha256';

const files = vi.hoisted(() => ({
    createManagedTempFileHandle: vi.fn(),
    releaseManagedTempFileHandle: vi.fn(),
}));

vi.mock('@app/utils/platform', () => ({ isDesktopPlatformActive: () => true }));
vi.mock('@app/utils/platformDocuments', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    getDocumentFilesCapability: () => files,
}));

describe('scan cleanup source SHA-256 bridge', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        files.createManagedTempFileHandle.mockResolvedValue({
            path: '/working/book.pdf',
            size: 1,
            sha256: 'A'.repeat(64),
            leaseId: 'scan-cleanup-hash-lease',
            revision: null,
        });
        files.releaseManagedTempFileHandle.mockResolvedValue(true);
    });

    it('uses the main-owned managed-file hash and releases its lease', async () => {
        const enabled = ref(true);
        const sourcePath = ref(requireDocumentRef('/working/book.pdf'));
        const documentRevision = ref('revision-1');
        let sourceSha256: ReturnType<typeof useScanCleanupSourceSha256> | null = null;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    sourceSha256 = useScanCleanupSourceSha256({
                        enabled,
                        sourcePath,
                        documentRevision,
                        sha256: ref(null),
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);

        await vi.waitFor(() => expect(sourceSha256?.sha256.value).toBe('a'.repeat(64)));
        expect(files.createManagedTempFileHandle).toHaveBeenCalledWith('/working/book.pdf');
        expect(files.releaseManagedTempFileHandle).toHaveBeenCalledWith('scan-cleanup-hash-lease');

        app.unmount();
        host.remove();
    });

    // Scan cleanup's document settings wait on this state: a hash that is
    // still being read is not a missing one, and a failed read can be retried.
    it('tells the Scan cleanup surface whether the hash is pending, ready or failed', async () => {
        let resolveHandle!: (handle: unknown) => void;
        files.createManagedTempFileHandle.mockRejectedValueOnce(new Error('document is not readable')).mockReturnValueOnce(
            new Promise((resolve) => {
                resolveHandle = resolve;
            }),
        );
        let identity: IScanCleanupSourceIdentity | null = null;
        const Surface = defineComponent({
            setup() {
                identity = inject(scanCleanupSourceIdentityKey, null);
                return () => h('div');
            },
        });
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    const source = useScanCleanupSourceSha256({
                        enabled: ref(true),
                        sourcePath: ref(requireDocumentRef('/working/book.pdf')),
                        documentRevision: ref('revision-1'),
                        sha256: ref(null),
                    });
                    // The document holds the acquisition; its view provides the state.
                    provide(scanCleanupSourceIdentityKey, source.identity);
                    return () => h(Surface);
                },
            }),
        );
        app.mount(host);
        const readState = () => (identity as IScanCleanupSourceIdentity | null)?.state.value;

        await vi.waitFor(() => expect(readState()).toBe('failed'));
        (identity as IScanCleanupSourceIdentity | null)?.retry();
        await vi.waitFor(() => expect(readState()).toBe('pending'));
        resolveHandle({
            path: '/working/book.pdf',
            size: 1,
            sha256: 'A'.repeat(64),
            leaseId: 'scan-cleanup-hash-lease',
            revision: null,
        });
        await vi.waitFor(() => expect(readState()).toBe('ready'));

        app.unmount();
        host.remove();
    });

    it('accepts an in-flight hash for the same document and revision even if enabled flips false mid-read', async () => {
        let resolveHandle!: (handle: unknown) => void;
        files.createManagedTempFileHandle.mockReturnValueOnce(
            new Promise((resolve) => {
                resolveHandle = resolve;
            }),
        );
        const enabled = ref(true);
        const sha256 = ref<string | null>(null);
        let sourceSha256: ReturnType<typeof useScanCleanupSourceSha256> | null = null;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    sourceSha256 = useScanCleanupSourceSha256({
                        enabled,
                        sourcePath: ref(requireDocumentRef('/working/book.pdf')),
                        documentRevision: ref('revision-1'),
                        sha256,
                    });
                    return () => h('div');
                },
            }),
        );
        app.mount(host);

        await vi.waitFor(() => expect(sourceSha256?.identity.state.value).toBe('pending'));
        enabled.value = false;
        await Promise.resolve();

        resolveHandle({
            path: '/working/book.pdf',
            size: 1,
            sha256: 'B'.repeat(64),
            leaseId: 'scan-cleanup-hash-lease',
            revision: null,
        });
        await vi.waitFor(() => expect(sourceSha256?.identity.state.value).toBe('ready'));
        expect(sha256.value).toBe('b'.repeat(64));
        expect(files.releaseManagedTempFileHandle).toHaveBeenCalledWith('scan-cleanup-hash-lease');

        app.unmount();
        host.remove();
    });
});
