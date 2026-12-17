import { createHash } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BrowserDocumentStore } from '@app/platform/browserDocumentStore';
import { createBrowserStoreStagedArtifact, readBrowserStoreStagedArtifact } from '@app/platform/browser/browserStagedArtifact';
import { MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';

const PDF_OPTIONS = {
    mimeType: 'application/pdf',
    kind: 'source',
    saveKind: 'pdf',
} as const;

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

async function sha256OfBlob(blob: Blob) {
    return sha256(await blob.bytes());
}

function stagedValidations() {
    return {
        structureCheck: false,
        tailCheck: true,
        semanticCheck: true,
        fsynced: true,
        semanticScopeSha256: 'a'.repeat(64),
    };
}

describe('browser staged artifact receipt', () => {
    beforeEach(() => {
        vi.unstubAllGlobals();
        vi.stubGlobal('window', { localStorage: new MemoryStorage() });
        vi.stubGlobal('document', { cookie: '' });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('rejects staged bytes whose range hash does not match the receipt', async () => {
        const store = new BrowserDocumentStore();
        const stagedBytes = Uint8Array.of(37, 80, 68, 70, 4);
        const stagedRef = await store.createStoredDocument('mismatched.pdf', stagedBytes, {
            ...PDF_OPTIONS,
            kind: 'output',
            retention: 'transient',
        });
        const artifact = await createBrowserStoreStagedArtifact(store, stagedRef, {
            leaseId: 'browser-mismatch-lease',
            sha256: 'b'.repeat(64),
            validations: stagedValidations(),
        });

        await expect(readBrowserStoreStagedArtifact(store, artifact, { sha256: sha256OfBlob })).rejects.toThrow(
            'does not match its receipt',
        );
    });

    it('rejects staged bytes after their browser-store revision changes', async () => {
        const store = new BrowserDocumentStore();
        const stagedBytes = Uint8Array.of(37, 80, 68, 70, 9);
        const stagedRef = await store.createStoredDocument('stale-staged-output.pdf', stagedBytes, {
            ...PDF_OPTIONS,
            kind: 'output',
            retention: 'transient',
        });
        const stagedArtifact = await createBrowserStoreStagedArtifact(store, stagedRef, {
            leaseId: 'browser-stale-staged-lease',
            sha256: sha256(stagedBytes),
            validations: stagedValidations(),
        });
        await store.write(stagedRef, Uint8Array.of(37, 80, 68, 70, 7), {
            expectedDocumentRevisionToken: (await store.getDocumentRevision(stagedRef)).token,
        });

        await expect(readBrowserStoreStagedArtifact(store, stagedArtifact, { sha256: sha256OfBlob })).rejects.toThrow(
            'changed after staging',
        );
    });
});
