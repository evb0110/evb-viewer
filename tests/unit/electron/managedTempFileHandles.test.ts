import { createHash } from 'node:crypto';
import {
    appendFileSync,
    chmodSync,
    existsSync,
    linkSync,
    mkdtempSync,
    mkdirSync,
    readFileSync,
    renameSync,
    realpathSync,
    rmSync,
    statSync,
    symlinkSync,
    utimesSync,
    writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
    inspect: vi.fn(),
    path: '',
}));

function changeFileModeAfterCtimeAdvances(path: string, initialMode: number) {
    const initialCtimeNs = statSync(path, { bigint: true }).ctimeNs;
    for (let attempt = 0; attempt < 100; attempt += 1) {
        chmodSync(path, initialMode ^ (attempt % 2 === 0 ? 0o100 : 0o200));
        if (statSync(path, { bigint: true }).ctimeNs !== initialCtimeNs) {
            return;
        }
    }
    throw new Error('Filesystem ctime did not advance after repeated mode changes');
}

/** What the writer of a staged artifact carries: its byte pass's digest and its own handle's stat after writing. */
function writtenFingerprint(path: string) {
    const bytes = readFileSync(path);
    return {
        trustedFingerprint: {
            bytes: bytes.byteLength,
            sha256: createHash('sha256').update(bytes).digest('hex'),
            writtenFile: statSync(path, { bigint: true }),
        },
    };
}

vi.mock('@electron/features/documents/main/documentFilePathResolution', () => ({
    resolveExistingReadableBinaryPath: vi.fn(async () => mocks.path),
    resolveExistingReadableDocumentOrImagePath: vi.fn(async () => mocks.path),
}));
vi.mock('@electron/engine', () => ({
    runDesktopEngine: async (_job: unknown, [path]: string[]) => ({ report: await mocks.inspect(path) }),
}));

describe('managed temporary file handles', () => {
    let directory = '';

    beforeEach(async () => {
        directory = mkdtempSync(join(tmpdir(), 'evb-managed-handle-'));
        mocks.path = join(directory, 'large.pdf');
        writeFileSync(mocks.path, Buffer.from('managed-file-content'));
        mocks.inspect.mockImplementation(async (path: string) => {
            const bytes = readFileSync(path);
            return {
                bytes: bytes.byteLength,
                sha256: createHash('sha256').update(bytes).digest('hex'),
            };
        });
        const { clearManagedTempFileHandlesForTests } = await import('@electron/features/documents/main/managedTempFileHandles');
        clearManagedTempFileHandlesForTests();
        const { setDocumentStoreRootForTests } = await import('@electron/file-access/documentStore');
        await setDocumentStoreRootForTests(join(directory, 'store'));
    });

    afterEach(async () => {
        const { clearManagedTempFileHandlesForTests } = await import('@electron/features/documents/main/managedTempFileHandles');
        clearManagedTempFileHandlesForTests();
        const { setDocumentStoreRootForTests } = await import('@electron/file-access/documentStore');
        await setDocumentStoreRootForTests(null);
        rmSync(directory, {
            force: true,
            recursive: true,
        });
    });

    it('issues an off-main fingerprint lease that only its owner can release', async () => {
        const { createManagedTempFileHandle, releaseManagedTempFileHandle } =
            await import('@electron/features/documents/main/managedTempFileHandles');

        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);

        expect(handle).toMatchObject({
            path: mocks.path,
            size: Buffer.byteLength('managed-file-content'),
            sha256: createHash('sha256').update('managed-file-content').digest('hex'),
            revision: null,
        });
        expect(mocks.inspect).toHaveBeenCalledWith(mocks.path);
        expect(releaseManagedTempFileHandle({ senderId: 7 }, handle.leaseId)).toBe(false);
        expect(releaseManagedTempFileHandle({ senderId: 42 }, handle.leaseId)).toBe(true);
        expect(releaseManagedTempFileHandle({ senderId: 42 }, handle.leaseId)).toBe(false);
    });

    it('fingerprints the materialized working-copy bytes instead of the original', async () => {
        const originalPath = join(directory, 'original.pdf');
        writeFileSync(originalPath, 'original-file-content');
        const { commitDocumentMutation, openDocumentFromFile } = await import('@electron/file-access/documentStore');
        const edited = mocks.path;
        const document = await openDocumentFromFile(originalPath, { ownerWebContentsId: 42 });
        await commitDocumentMutation(document, null, { kind: 'rewrite', source: edited }, 'write');
        mocks.path = document.ref;
        const { createManagedTempFileHandle } = await import('@electron/features/documents/main/managedTempFileHandles');

        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);

        expect(handle.sha256).toBe(createHash('sha256').update('managed-file-content').digest('hex'));
    });

    it('rejects an original changed during fingerprinting', async () => {
        const originalPath = join(directory, 'original.pdf');
        renameSync(mocks.path, originalPath);
        const { openDocumentFromFile } = await import('@electron/file-access/documentStore');
        mocks.path = (await openDocumentFromFile(originalPath, { ownerWebContentsId: 42 })).ref;
        const replaceOriginal = () => {
            const replacementPath = join(directory, 'replacement.pdf');
            writeFileSync(replacementPath, 'changed-source-bytes');
            renameSync(replacementPath, originalPath);
        };
        mocks.inspect.mockImplementationOnce(async (path: string) => {
            const bytes = readFileSync(path);
            replaceOriginal();
            return {
                bytes: bytes.byteLength,
                sha256: createHash('sha256').update(bytes).digest('hex'),
            };
        });
        const { createManagedTempFileHandle } = await import('@electron/features/documents/main/managedTempFileHandles');

        await expect(createManagedTempFileHandle({ senderId: 42 }, mocks.path)).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
        expect(existsSync(mocks.path)).toBe(false);
    });

    it('retains a cleanup lease for retry when file removal fails', async () => {
        const { createManagedTempFileHandle, getManagedTempFileCleanupStateForTests, releaseManagedTempFileHandle } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path, { cleanupOnRelease: true });
        const heldPath = `${mocks.path}.held`;
        renameSync(mocks.path, heldPath);
        mkdirSync(mocks.path);

        expect(releaseManagedTempFileHandle({ senderId: 42 }, handle.leaseId)).toBe(true);
        await vi.waitFor(() =>
            expect(getManagedTempFileCleanupStateForTests(handle.leaseId)).toEqual({
                exists: true,
                pending: false,
            }),
        );
        rmSync(mocks.path, { recursive: true });
        renameSync(heldPath, mocks.path);

        expect(releaseManagedTempFileHandle({ senderId: 42 }, handle.leaseId)).toBe(true);
        await vi.waitFor(() =>
            expect(getManagedTempFileCleanupStateForTests(handle.leaseId)).toEqual({
                exists: false,
                pending: false,
            }),
        );
        expect(() => statSync(mocks.path)).toThrow();
        expect(releaseManagedTempFileHandle({ senderId: 42 }, handle.leaseId)).toBe(false);
    });

    it('resolves only owner-bound handles whose bytes, hash, and revision are unchanged', async () => {
        const { createManagedTempFileHandle, resolveManagedTempFileHandle } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);

        await expect(resolveManagedTempFileHandle({ senderId: 42 }, handle)).resolves.toEqual(handle);
        await expect(resolveManagedTempFileHandle({ senderId: 7 }, handle)).rejects.toThrow('another renderer');

        writeFileSync(mocks.path, Buffer.from('changed'));
        await expect(resolveManagedTempFileHandle({ senderId: 42 }, handle)).rejects.toThrow('content or revision changed');
    });

    it('authorizes every app-temp path operation only for its live owner and revokes it on teardown', async () => {
        const { assertManagedTempPathAccess, createManagedTempFileHandle, revokeManagedTempFileHandlesForSender } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);
        const aliasPath = join(directory, 'alias.pdf');
        symlinkSync(mocks.path, aliasPath);

        const canonicalPath = realpathSync.native(mocks.path);
        expect(assertManagedTempPathAccess({ senderId: 42 }, mocks.path)).toBe(canonicalPath);
        expect(assertManagedTempPathAccess({ senderId: 42 }, aliasPath)).toBe(canonicalPath);
        expect(assertManagedTempPathAccess({ senderId: 7 }, aliasPath)).toBeNull();
        revokeManagedTempFileHandlesForSender(42);
        expect(assertManagedTempPathAccess({ senderId: 42 }, mocks.path)).toBeUndefined();
        expect(assertManagedTempPathAccess({ senderId: 7 }, aliasPath)).toBeUndefined();
        expect(handle.leaseId).toEqual(expect.any(String));
        const renewed = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);
        expect(renewed.leaseId).not.toBe(handle.leaseId);
        expect(assertManagedTempPathAccess({ senderId: 42 }, aliasPath)).toBe(canonicalPath);
    });

    it('keeps typed staged artifact evidence authoritative for its owner-bound lease', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );

        expect(artifact).toMatchObject({
            receiptVersion: 1,
            artifactKind: 'pdf',
            path: mocks.path,
            fileIdentity: { platform: process.platform === 'win32' ? 'win32' : 'posix' },
        });
        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).resolves.toEqual(artifact);
        await expect(resolveTypedStagedArtifact({ senderId: 7 }, artifact)).rejects.toThrow('another renderer');
        await expect(
            resolveTypedStagedArtifact(
                { senderId: 42 },
                {
                    ...artifact,
                    validations: {
                        ...artifact.validations,
                        tailCheck: true,
                    },
                },
            ),
        ).rejects.toThrow('altered');
    });

    it('rejects a trusted incremental fingerprint whose byte count drifted', async () => {
        const { createTypedStagedArtifact } = await import('@electron/features/documents/main/managedTempFileHandles');
        const trustedFingerprint = {
            ...writtenFingerprint(mocks.path).trustedFingerprint,
            bytes: statSync(mocks.path).size + 1,
        };

        await expect(
            createTypedStagedArtifact(
                { senderId: 42 },
                mocks.path,
                {
                    structureCheck: false,
                    tailCheck: true,
                    semanticCheck: false,
                    fsynced: true,
                },
                { trustedFingerprint },
            ),
        ).rejects.toThrow('changed while its receipt was being created');
        expect(mocks.inspect).not.toHaveBeenCalled();
    });

    it('invalidates receipt reuse after size drift', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );

        appendFileSync(mocks.path, 'x');

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('missing');
    });

    it('invalidates receipt reuse after ctime drift', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );
        const fileStat = statSync(mocks.path);

        changeFileModeAfterCtimeAdvances(mocks.path, fileStat.mode);

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
    });

    it('invalidates receipt reuse after a same-size rewrite', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );

        const fileStat = statSync(mocks.path);
        writeFileSync(mocks.path, Buffer.from('rewritten-file-bytes'));
        utimesSync(mocks.path, fileStat.atime, new Date(fileStat.mtimeMs + 2_000));

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
    });

    it('invalidates receipt reuse after atomic same-size identity replacement', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );
        const replacementPath = join(directory, 'replacement.pdf');
        writeFileSync(replacementPath, Buffer.from('managed-file-content'));

        renameSync(replacementPath, mocks.path);

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
    });

    it('keeps validation flags and qpdf warnings authoritative against mutation', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const validations = {
            structureCheck: true,
            tailCheck: true,
            semanticCheck: false,
            fsynced: true,
            structureResult: {
                isValid: true,
                tool: 'native' as const,
                errors: [] as string[],
                warnings: ['original warning'],
            },
        };
        const artifact = await createTypedStagedArtifact({ senderId: 42 }, mocks.path, validations, writtenFingerprint(mocks.path));
        const rendererQpdfResult = artifact.validations.structureResult
            ? {
                  ...artifact.validations.structureResult,
                  errors: [...artifact.validations.structureResult.errors],
                  warnings: [...artifact.validations.structureResult.warnings],
              }
            : undefined;
        const rendererArtifact = {
            ...artifact,
            validations: {
                ...artifact.validations,
                ...(rendererQpdfResult === undefined ? {} : { structureResult: rendererQpdfResult }),
            },
        };
        expect(Object.isFrozen(artifact)).toBe(true);
        expect(Object.isFrozen(artifact.validations)).toBe(true);
        expect(Object.isFrozen(artifact.validations.structureResult)).toBe(true);

        validations.tailCheck = false;
        validations.structureResult.warnings.push('input mutation');
        rendererArtifact.validations.fsynced = false;
        rendererQpdfResult?.warnings.push('receipt mutation');

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, rendererArtifact)).rejects.toThrow('altered');
        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).resolves.toMatchObject({
            validations: {
                tailCheck: true,
                fsynced: true,
                structureResult: { warnings: ['original warning'] },
            },
        });
    });

    it.runIf(process.platform !== 'win32')('invalidates a symlink substitution', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );
        const movedPath = join(directory, 'moved.pdf');
        renameSync(mocks.path, movedPath);
        symlinkSync(movedPath, mocks.path);

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
    });

    it.runIf(process.platform !== 'win32')('invalidates a hard-link substitution witness', async () => {
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );
        const linkedPath = join(directory, 'linked.pdf');
        linkSync(mocks.path, linkedPath);

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
    });

    it('grants nothing from a staged receipt released while it was being checked', async () => {
        const handles = await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await handles.createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );

        const resolving = handles.resolveTypedStagedArtifact({ senderId: 42 }, artifact);
        handles.releaseManagedTempFileHandle({ senderId: 42 }, artifact.leaseId);

        await expect(resolving).rejects.toThrow('missing, expired, altered, or belongs to another renderer');
    });

    it('invalidates a receipt after revision drift', async () => {
        const { commitDocumentMutation, openDocumentFromFile } = await import('@electron/file-access/documentStore');
        const document = await openDocumentFromFile(mocks.path, { ownerWebContentsId: 42 });
        const edited = join(directory, 'edited.pdf');
        writeFileSync(edited, 'edited-content');
        mocks.path = join(dirname(document.ref), '.staged.pdf');
        writeFileSync(mocks.path, 'staged-content');
        const { createTypedStagedArtifact, resolveTypedStagedArtifact } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const artifact = await createTypedStagedArtifact(
            { senderId: 42 },
            mocks.path,
            {
                structureCheck: false,
                tailCheck: false,
                semanticCheck: false,
                fsynced: false,
            },
            writtenFingerprint(mocks.path),
        );
        await commitDocumentMutation(document, null, { kind: 'rewrite', source: edited }, 'write');

        await expect(resolveTypedStagedArtifact({ senderId: 42 }, artifact)).rejects.toThrow('changed after staging');
    });
    it('rejects a managed handle whose bytes changed in place at the same size', async () => {
        const { createManagedTempFileHandle, resolveManagedTempFileHandle } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);
        const fileStat = statSync(mocks.path);
        writeFileSync(mocks.path, Buffer.from('rewritten-file-bytes'));
        utimesSync(mocks.path, fileStat.atime, new Date(fileStat.mtimeMs + 2_000));

        await expect(resolveManagedTempFileHandle({ senderId: 42 }, handle)).rejects.toThrow('content or revision changed');
        await expect(resolveManagedTempFileHandle({ senderId: 42 }, handle)).rejects.toThrow('missing');
        expect(mocks.inspect).toHaveBeenCalledTimes(1);
    });

    it('ends the lease of an original-backed handle whose original another program replaced', async () => {
        const originalPath = join(directory, 'original.pdf');
        renameSync(mocks.path, originalPath);
        const { openDocumentFromFile } = await import('@electron/file-access/documentStore');
        mocks.path = (await openDocumentFromFile(originalPath, { ownerWebContentsId: 42 })).ref;
        const { createManagedTempFileHandle, getManagedTempFileCleanupStateForTests, resolveManagedTempFileHandle } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);
        const replacementPath = join(directory, 'replacement.pdf');
        writeFileSync(replacementPath, 'another-programs-text');
        renameSync(replacementPath, originalPath);

        await expect(resolveManagedTempFileHandle({ senderId: 42 }, handle)).rejects.toThrow('content or revision changed');
        expect(getManagedTempFileCleanupStateForTests(handle.leaseId)).toEqual({ exists: false, pending: false });
    });

    it.each([
        [
            'revoked with its renderer',
            (_leaseId: string, end: typeof import('@electron/features/documents/main/managedTempFileHandles')) =>
                end.revokeManagedTempFileHandlesForSender(42),
        ],
    ])('grants nothing from a managed handle %s while it was being checked', async (_how, endLease) => {
        const handles = await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await handles.createManagedTempFileHandle({ senderId: 42 }, mocks.path);

        const resolving = handles.resolveManagedTempFileHandle({ senderId: 42 }, handle);
        endLease(handle.leaseId, handles);

        await expect(resolving).rejects.toThrow('missing, expired, or belongs to another renderer');
        expect(handles.getManagedTempFileCleanupStateForTests(handle.leaseId)).toEqual({ exists: false, pending: false });
    });

    it('refuses a receipt for a same-length file put at the path after its writer closed it', async () => {
        const { createTypedStagedArtifact } = await import('@electron/features/documents/main/managedTempFileHandles');
        const written = writtenFingerprint(mocks.path);
        const replacementPath = join(directory, 'replacement.pdf');
        writeFileSync(replacementPath, Buffer.from('MANAGED-FILE-CONTENT'));
        renameSync(replacementPath, mocks.path);

        await expect(
            createTypedStagedArtifact(
                { senderId: 42 },
                mocks.path,
                {
                    structureCheck: false,
                    tailCheck: true,
                    semanticCheck: false,
                    fsynced: true,
                },
                written,
            ),
        ).rejects.toThrow('changed while its receipt was being created');
    });

    it('rejects a managed handle whose digest the renderer altered', async () => {
        const { createManagedTempFileHandle, resolveManagedTempFileHandle } =
            await import('@electron/features/documents/main/managedTempFileHandles');
        const handle = await createManagedTempFileHandle({ senderId: 42 }, mocks.path);

        await expect(resolveManagedTempFileHandle({ senderId: 42 }, { ...handle, sha256: 'a'.repeat(64) })).rejects.toThrow(
            'missing, expired, or belongs to another renderer',
        );
        await expect(resolveManagedTempFileHandle({ senderId: 42 }, handle)).resolves.toEqual(handle);
    });
});
