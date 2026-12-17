import { describe, expect, it } from 'vitest';
import {
    createBrowserStoreFileIdentity,
    isBrowserStoreStagedArtifact,
    isTypedStagedArtifact,
    TYPED_STAGED_ARTIFACT_SCHEMA,
} from '@contracts/stagedArtifacts';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireLeaseId } from '@contracts/shared';
import * as v from 'valibot';

const SHA256 = 'a'.repeat(64);
const BROWSER_DOCUMENT_REF = requireDocumentRef('browser://documents/browser-id/staged.pdf');
const BROWSER_REVISION = requireDocumentRevisionToken('drt1:browser:revision-1');

function createArtifact() {
    return {
        receiptVersion: 1 as const,
        artifactKind: 'pdf' as const,
        path: requireDocumentRef('/tmp/staged.pdf'),
        size: 512,
        sha256: SHA256,
        fileIdentity: {
            platform: 'posix' as const,
            deviceId: '16777234',
            inode: '918273645',
        },
        validations: {
            structureCheck: true,
            tailCheck: true,
            semanticCheck: true,
            fsynced: false,
            structureResult: {
                isValid: true,
                tool: 'native' as const,
                errors: [],
                warnings: ['object stream warning'],
            },
            semanticScopeSha256: 'b'.repeat(64),
            changedObjectRefsSha256: 'c'.repeat(64),
        },
        leaseId: requireLeaseId('lease-1'),
        revision: null,
    };
}

describe('typed staged artifact contracts', () => {
    it.each([
        {
            name: 'a native path in the browser identity',
            fileIdentity: {
                platform: 'browser',
                documentRef: '/tmp/staged.pdf',
                revisionToken: BROWSER_REVISION,
            },
        },
        {
            name: 'a browser identity whose revision differs from the artifact revision',
            fileIdentity: {
                platform: 'browser',
                documentRef: BROWSER_DOCUMENT_REF,
                revisionToken: 'drt1:browser:other-revision',
            },
        },
    ])('rejects browser identity with $name', ({ fileIdentity }) => {
        const artifact = {
            ...createArtifact(),
            path: BROWSER_DOCUMENT_REF,
            fileIdentity,
            revision: BROWSER_REVISION,
        };

        expect(v.safeParse(TYPED_STAGED_ARTIFACT_SCHEMA, artifact, { abortEarly: true }).success).toBe(false);
        expect(isBrowserStoreStagedArtifact(artifact)).toBe(false);
    });

    it('requires a current browser revision for browser-store staged artifacts', () => {
        const artifact = {
            ...createArtifact(),
            path: BROWSER_DOCUMENT_REF,
            fileIdentity: createBrowserStoreFileIdentity(BROWSER_DOCUMENT_REF, BROWSER_REVISION),
            revision: null,
        };

        expect(v.safeParse(TYPED_STAGED_ARTIFACT_SCHEMA, artifact, { abortEarly: true }).success).toBe(false);
        expect(isBrowserStoreStagedArtifact(artifact)).toBe(false);
    });

    it('rejects browser identity construction for non-browser refs', () => {
        expect(() => createBrowserStoreFileIdentity(requireDocumentRef('/tmp/staged.pdf'), BROWSER_REVISION)).toThrow(TypeError);
        expect(() => createBrowserStoreFileIdentity(BROWSER_DOCUMENT_REF, ' ' as typeof BROWSER_REVISION)).toThrow(TypeError);
    });

    it.each([
        { receiptVersion: 3 },
        { sha256: 'not-a-digest' },
        {
            validations: {
                structureCheck: true,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
        },
    ])('rejects malformed receipt input %#', (override) => {
        expect(
            v.safeParse(
                TYPED_STAGED_ARTIFACT_SCHEMA,
                {
                    ...createArtifact(),
                    ...override,
                },
                { abortEarly: true },
            ).success,
        ).toBe(false);
        expect(
            isTypedStagedArtifact({
                ...createArtifact(),
                ...override,
            }),
        ).toBe(false);
    });
});
