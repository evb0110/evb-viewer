import { createHash, randomUUID } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, ref, shallowRef, type Ref } from 'vue';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { analyzePdfConformancePath } from '@electron/features/documents/main/pdfConformancePathAnalysis';
import type { IDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import { createDocumentConformance } from '@app/modules/workspace-shell/composables/document-session/createDocumentConformance';
import { createDocumentPersistence } from '@app/modules/workspace-shell/composables/document-session/createDocumentPersistence';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import type { TTranslateFn } from '@i18n-app';

const TIMEOUT_MS = 120_000;

let tempRoot = '';
let testStoreRoot = '';

const platformMocks = vi.hoisted(() => ({
    documentFiles: {
        saveFileStructured: vi.fn(),
        savePdfAs: vi.fn(),
        getDocumentRevision: vi.fn(),
    },
    documentPdf: {
        analyzePdfConformance: vi.fn(),
    },
    documentWorkingCopy: {
        createWorkingCopyFromPath: vi.fn(),
        cleanupFile: vi.fn(async () => undefined),
    },
}));

const platformApi = createElectronPlatformApiFixture({
    documentFiles: platformMocks.documentFiles,
    documentPdf: platformMocks.documentPdf,
    documentWorkingCopy: platformMocks.documentWorkingCopy,
});

vi.mock('electron', () => ({
    app: { getPath: vi.fn(() => tempRoot) },
    webContents: { fromId: vi.fn(() => undefined) },
}));
vi.mock('@app/modules/pdf-viewer/public/documentSession', () => ({
    isPathPdfSource: (source: unknown) => typeof source === 'object' && source !== null && 'kind' in source && source.kind === 'path',
}));
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));

const store = await import('@electron/file-access/documentStore');
const { openFileAsDocument } = await import('@electron/features/documents/main/documentWorkingCopyHandlers');
const { savePdfAs } = await import('@electron/features/documents/main/documentSave.service');
const { getAppTempDirPath } = await import('@electron/utils/appTempDir');
const { resetPathValidatorCachesForTests } = await import('@electron/utils/pathValidator');

/** The conformance check reads only the revision token, which this harness sets directly. */
function createMinimalSessionState(): IDocumentSessionState & { documentRevisionToken: Ref<TDocumentRevisionToken | null> } {
    const workingCopyPath = ref<TDocumentRef | null>(null);
    const originalPath = ref<TDocumentRef | null>(null);
    const documentRevisionToken = ref<TDocumentRevisionToken | null>(null);
    return {
        commitFile: () => {},
        error: ref(null),
        failurePresentation: shallowRef(null),
        fileName: computed(() => originalPath.value),
        isDirty: ref(false),
        isElectron: computed(() => true),
        lastSaveMode: ref('rewrite'),
        originalPath,
        pdfConformanceAnalysisState: ref('none'),
        pdfConformanceProfile: ref(null),
        pdfData: shallowRef(null),
        pdfRasterDisplayProfile: ref(null),
        pdfReloadSrc: shallowRef(null),
        pdfSrc: shallowRef(null),
        publishPdfSource: () => ({ finished: Promise.resolve({ status: 'presented' as const }) }) as never,
        pendingDjvu: ref(null),
        wasEncrypted: ref(false),
        requiresSaveAsOnFirstSave: ref(false),
        recoveryDirtyBaseline: ref(false),
        workingCopyPath,
        openedWorkingCopyPath: ref(null),
        documentRevisionInfo: ref(null),
        documentRevisionToken,
        isActiveWorkingCopy: (path) => workingCopyPath.value === path,
        resetForClose: () => {},
    };
}

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function hasBinary(name: string) {
    try {
        execFileSync(name, ['-v'], { stdio: 'ignore' });
        return true;
    } catch {
        return false;
    }
}

const HAS_PDFSIG = hasBinary('pdfsig');

function verifyPdfSigValid(filePath: string) {
    const stdout = execFileSync('pdfsig', ['-nocert', filePath], {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    expect(stdout).toContain('Signature Validation: Signature is Valid.');
    return stdout;
}

function encryptWithExternalQpdf(inputPath: string, outputPath: string, userPassword: string, ownerPassword: string) {
    execFileSync('qpdf', ['--encrypt', userPassword, ownerPassword, '256', '--', inputPath, outputPath], { encoding: 'utf8' });
}

/**
 * Builds a minimal PDF fixture, optionally cryptographically signed via OpenSSL
 * CMS (`adbe.pkcs7.detached`, SHA-256) and optionally carrying xref damage
 * (`object 8` referenced by `/ViewerPreferences` points to a mismatched `99 0 obj`
 * header, matching `native/pdf-page-ops/tests/fixtures/damaged-recovery/object-identity.pdf`).
 */
async function buildPdfFixture(
    dir: string,
    options: {
        signed: boolean;
        damagedXref: boolean;
        keyPath?: string;
        certPath?: string;
    },
): Promise<Uint8Array> {
    const content = 'BT /F1 12 Tf 72 720 Td (Signed test PDF) Tj ET\n';
    const sigPlaceholderHexLen = 8192;
    const byteRangePlaceholder = '[0 0000000000 0000000000 0000000000]';
    const objs = new Map<number, string>([
        [
            1,
            `<< /Type /Catalog /Pages 2 0 R${
                options.signed ? ' /AcroForm << /Fields [6 0 R] /SigFlags 3 >>' : ''
            }${options.damagedXref ? ' /ViewerPreferences 8 0 R' : ''} >>`,
        ],
        [2, '<< /Type /Pages /Kids [3 0 R] /Count 1 >>'],
        [
            3,
            `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R${
                options.signed ? ' /Annots [6 0 R]' : ''
            } >>`,
        ],
        [4, '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'],
        [5, `<< /Length ${String(Buffer.byteLength(content))} >>\nstream\n${content}endstream`],
    ]);
    if (options.signed) {
        objs.set(6, '<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /Rect [20 20 180 60] /P 3 0 R /F 4 /V 7 0 R >>');
        objs.set(
            7,
            `<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange ${byteRangePlaceholder} /Contents <${'0'.repeat(sigPlaceholderHexLen)}> /M (D:20261202000000Z) >>`,
        );
    }

    const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n', 'latin1')];
    let pos = chunks[0]!.byteLength;
    const offsets = new Map<number, number>();
    for (const oid of [...objs.keys()].sort((a, b) => a - b)) {
        offsets.set(oid, pos);
        const body = Buffer.from(`${oid} 0 obj\n${objs.get(oid)!}\nendobj\n`, 'latin1');
        chunks.push(body);
        pos += body.byteLength;
    }
    if (options.damagedXref) {
        const damagedOid = options.signed ? 8 : 6;
        if (!options.signed) {
            chunks[1] = Buffer.from(
                chunks[1]!.toString('latin1').replace('/ViewerPreferences 8 0 R', '/ViewerPreferences 6 0 R'),
                'latin1',
            );
        }
        offsets.set(damagedOid, pos);
        const mismatched = Buffer.from('99 0 obj\n<< /DisplayDocTitle true >>\nendobj\n', 'latin1');
        chunks.push(mismatched);
        pos += mismatched.byteLength;
    }

    const maxOid = Math.max(...offsets.keys());
    const xrefPos = pos;
    let xref = `xref\n0 ${maxOid + 1}\n0000000000 65535 f \n`;
    for (let oid = 1; oid <= maxOid; oid += 1) {
        xref += `${String(offsets.get(oid)!).padStart(10, '0')} 00000 n \n`;
    }
    xref += `trailer\n<< /Size ${maxOid + 1} /Root 1 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
    chunks.push(Buffer.from(xref, 'latin1'));
    const buf = Buffer.concat(chunks);

    if (!options.signed) {
        return new Uint8Array(buf);
    }

    const contentsMarker = Buffer.from('/Contents <', 'ascii');
    const ltPos = buf.indexOf(contentsMarker) + '/Contents '.length;
    const gtPos = ltPos + 1 + sigPlaceholderHexLen;
    const brMarker = Buffer.from(byteRangePlaceholder, 'ascii');
    const brPos = buf.indexOf(brMarker);
    const brText = `[0 ${ltPos} ${gtPos + 1} ${buf.byteLength - (gtPos + 1)}]`.padEnd(byteRangePlaceholder.length, ' ');
    buf.write(brText, brPos, 'ascii');

    const toSignPath = join(dir, `to-sign-${randomUUID()}.bin`);
    await writeFile(toSignPath, Buffer.concat([buf.subarray(0, ltPos), buf.subarray(gtPos + 1)]));
    const sigDer = execFileSync(
        'openssl',
        ['cms', '-sign', '-binary', '-in', toSignPath, '-signer', options.certPath!, '-inkey', options.keyPath!, '-outform', 'DER', '-md', 'sha256'],
        { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    const sigHex = sigDer.toString('hex');
    expect(sigHex.length).toBeLessThanOrEqual(sigPlaceholderHexLen);
    buf.write(sigHex, ltPos + 1, 'ascii');
    return new Uint8Array(buf);
}

describe('WS-08a signed-original publication safety across desktop open-time repair/decrypt', () => {
    let keyPath = '';
    let certPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        vi.unstubAllGlobals();
        vi.stubGlobal('window', { localStorage: new MemoryStorage() });
        vi.stubGlobal('document', { cookie: '' });
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-ws08a-int-'));
        testStoreRoot = join(getAppTempDirPath(), `ws08a-int-${randomUUID()}`);
        await mkdir(testStoreRoot, { recursive: true });
        resetPathValidatorCachesForTests();
        await store.setDocumentStoreRootForTests(testStoreRoot);
        keyPath = join(tempRoot, 'signer-key.pem');
        certPath = join(tempRoot, 'signer-cert.pem');
        execFileSync(
            'openssl',
            ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', keyPath, '-out', certPath, '-days', '365', '-subj', '/CN=EVB Test Signer'],
            { stdio: 'ignore' },
        );
    });

    afterEach(async () => {
        vi.unstubAllGlobals();
        await store.setDocumentStoreRootForTests(null);
        resetPathValidatorCachesForTests();
        await rm(testStoreRoot, { recursive: true, force: true });
        await rm(tempRoot, { recursive: true, force: true });
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    it(
        'protects signed damaged-xref and signed encrypted originals on desktop while keeping healthy signed and unsigned damaged files savable in place',
        async () => {
            // Build real cryptographically signed and unsigned fixtures.
            const signedDamagedBytes = await buildPdfFixture(tempRoot, { signed: true, damagedXref: true, keyPath, certPath });
            const signedHealthyBytes = await buildPdfFixture(tempRoot, { signed: true, damagedXref: false, keyPath, certPath });
            const unsignedDamagedBytes = await buildPdfFixture(tempRoot, { signed: false, damagedXref: true });

            const signedDamagedPath = join(tempRoot, 'signed-damaged.pdf') as TOpenPath;
            const signedHealthyPath = join(tempRoot, 'signed-healthy.pdf') as TOpenPath;
            const unsignedDamagedPath = join(tempRoot, 'unsigned-damaged.pdf') as TOpenPath;
            const signedEncryptedPath = join(tempRoot, 'signed-encrypted.pdf') as TOpenPath;
            await writeFile(signedDamagedPath, signedDamagedBytes);
            await writeFile(signedHealthyPath, signedHealthyBytes);
            await writeFile(unsignedDamagedPath, unsignedDamagedBytes);

            // Encrypt the signed healthy fixture using external OS qpdf.
            encryptWithExternalQpdf(signedHealthyPath, signedEncryptedPath, 'userpass', 'ownerpass');

            if (HAS_PDFSIG) {
                verifyPdfSigValid(signedDamagedPath);
                verifyPdfSigValid(signedHealthyPath);
            }

            const originalSignedDamagedSha = sha256(signedDamagedBytes);

            // (a) Desktop: signed + damaged xref -> rewritten at open, requiresSaveAsOnFirstSave=true, Save forces Save As.
            const openedSignedDamaged = await openFileAsDocument(signedDamagedPath, 1);
            expect(openedSignedDamaged.wasEncrypted).toBe(false);
            expect(openedSignedDamaged.requiresSaveAsOnFirstSave).toBe(true);
            const workingSignedDamagedFile = await store.requireDocumentFile(openedSignedDamaged.entry);
            expect(sha256(await readFile(workingSignedDamagedFile))).not.toBe(originalSignedDamagedSha);

            // Wire the session save gate + persistence for append-mode Save -> must route to Save As, not saveFileStructured.
            const state = createMinimalSessionState();
            const workingRef = requireDocumentRef(openedSignedDamaged.entry.ref);
            const originalRef = requireDocumentRef(signedDamagedPath);
            state.workingCopyPath.value = workingRef;
            state.originalPath.value = originalRef;
            state.documentRevisionToken.value = requireDocumentRevisionToken(store.documentRevisionToken(openedSignedDamaged.entry));
            state.requiresSaveAsOnFirstSave.value = openedSignedDamaged.requiresSaveAsOnFirstSave;

            const conformance = createDocumentConformance(state);
            await expect(conformance.shouldForceSaveAsForWorkingCopy('incremental', workingRef)).resolves.toBe(true);

            // Real desktop Save As choosing the signed original (or a symlink to it) must be rejected without touching the file.
            const signedDamagedSymlink = join(tempRoot, 'signed-damaged-symlink.pdf');
            await symlink(signedDamagedPath, signedDamagedSymlink);
            const saveDialogContext = {
                sender: {} as import('@electron/features/documents/documentsContexts').IDocumentsDialogContext['sender'],
                senderId: 1,
                parentWindow: null,
            };
            await expect(
                savePdfAs(saveDialogContext, workingRef, { forbidOverwriteOriginal: true }, async () => signedDamagedPath, {
                    expectedDocumentRevisionToken: state.documentRevisionToken.value,
                }),
            ).rejects.toThrow('Cannot overwrite the signed original PDF');
            await expect(
                savePdfAs(saveDialogContext, workingRef, { forbidOverwriteOriginal: true }, async () => signedDamagedSymlink, {
                    expectedDocumentRevisionToken: state.documentRevisionToken.value,
                }),
            ).rejects.toThrow('Cannot overwrite the signed original PDF');
            expect(sha256(await readFile(signedDamagedPath))).toBe(originalSignedDamagedSha);

            const savedCopyPath = requireDocumentRef(join(tempRoot, 'signed-damaged-copy.pdf'));
            platformMocks.documentFiles.savePdfAs.mockResolvedValueOnce(savedCopyPath);
            platformMocks.documentWorkingCopy.createWorkingCopyFromPath.mockResolvedValueOnce(workingRef);
            platformMocks.documentFiles.getDocumentRevision.mockResolvedValue({
                version: 1,
                token: state.documentRevisionToken.value,
                documentRef: workingRef,
                authority: 'electron-working-copy',
                contentRevision: 1,
                mintedAt: 1,
            });
            const persistence = createDocumentPersistence(state, {
                refreshDocumentRevisionToken: async () => true,
                deferPdfConformanceProfile: () => {},
                captureHistoryCleanState: () => async () => {},
                readPdfStateFromPath: async () => ({ pdfData: new Uint8Array(), pdfSrc: new Blob() }),
                shouldForceSaveAsForWorkingCopy: conformance.shouldForceSaveAsForWorkingCopy,
                t: ((key: string) => key) as TTranslateFn,
                toPdfBlob: (bytes) => new Blob([bytes as BlobPart], { type: 'application/pdf' }),
            });

            const saveResult = await persistence.saveWorkingCopy({ saveMode: 'incremental' });
            expect(saveResult.success).toBe(true);
            expect(saveResult.didSaveAs).toBe(true);
            expect(platformMocks.documentFiles.savePdfAs).toHaveBeenCalledTimes(1);
            expect(platformMocks.documentFiles.savePdfAs).toHaveBeenCalledWith(
                workingRef,
                { forbidOverwriteOriginal: true, preferDirectCopy: true },
                { expectedDocumentRevisionToken: state.documentRevisionToken.value },
            );
            expect(platformMocks.documentFiles.saveFileStructured).not.toHaveBeenCalled();

            // Original signed damaged-xref file is untouched and still cryptographically valid.
            expect(sha256(await readFile(signedDamagedPath))).toBe(originalSignedDamagedSha);
            if (HAS_PDFSIG) {
                verifyPdfSigValid(signedDamagedPath);
            }

            // (b) Desktop: signed + healthy xref -> NOT rewritten, requiresSaveAsOnFirstSave=false, append-mode Save allowed.
            const openedSignedHealthy = await openFileAsDocument(signedHealthyPath, 2);
            expect(openedSignedHealthy.wasEncrypted).toBe(false);
            expect(openedSignedHealthy.requiresSaveAsOnFirstSave).toBe(false);
            const healthyProfile = await analyzePdfConformancePath(signedHealthyPath, { markerEvidence: 'structural-only' });
            expect(healthyProfile.isSigned).toBe(true);
            state.workingCopyPath.value = requireDocumentRef(openedSignedHealthy.entry.ref);
            state.originalPath.value = requireDocumentRef(signedHealthyPath);
            state.documentRevisionToken.value = requireDocumentRevisionToken(store.documentRevisionToken(openedSignedHealthy.entry));
            state.requiresSaveAsOnFirstSave.value = false;
            platformMocks.documentPdf.analyzePdfConformance.mockResolvedValueOnce(healthyProfile);
            await expect(conformance.shouldForceSaveAsForWorkingCopy('incremental', requireDocumentRef(openedSignedHealthy.entry.ref))).resolves.toBe(
                false,
            );
            // Appending a note to the healthy signed PDF keeps the original signature valid.
            const appendedSignedPath = join(tempRoot, 'signed-healthy-appended.pdf');
            await writeFile(appendedSignedPath, signedHealthyBytes);
            const appended = await runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'saveMutations',
                        payload: {
                            modifiedAt: 'D:20261202120000Z',
                            mutations: {
                                freeTextNotes: [
                                    {
                                        author: 'ws08a-test',
                                        color: null,
                                        createdAt: 1,
                                        markerRect: { left: 0.2, top: 0.2, width: 0.2, height: 0.08 },
                                        pageIndex: 0,
                                        stableKey: 'ws08a:note-1',
                                        text: 'Appended note',
                                    },
                                ],
                            },
                        },
                    },
                },
                [appendedSignedPath],
                { outputPath: appendedSignedPath },
            );
            expect(appended.report.appended).toBe(true);
            if (HAS_PDFSIG) {
                verifyPdfSigValid(appendedSignedPath);
            }

            // (c) Desktop: unsigned + damaged xref -> rewritten, conformance-repair probes isSigned=false -> requiresSaveAsOnFirstSave=false.
            const openedUnsignedDamaged = await openFileAsDocument(unsignedDamagedPath, 3);
            expect(openedUnsignedDamaged.wasEncrypted).toBe(false);
            expect(openedUnsignedDamaged.requiresSaveAsOnFirstSave).toBe(false);

            // (e) Desktop: signed + encrypted -> decrypted, probes decrypted bytes -> requiresSaveAsOnFirstSave=true.
            const originalEncryptedSha = sha256(await readFile(signedEncryptedPath));
            const openedSignedEncrypted = await openFileAsDocument(signedEncryptedPath, 4, { passwordBytes: new TextEncoder().encode('userpass') });
            expect(openedSignedEncrypted.wasEncrypted).toBe(true);
            expect(openedSignedEncrypted.requiresSaveAsOnFirstSave).toBe(true);
            expect(sha256(await readFile(signedEncryptedPath))).toBe(originalEncryptedSha);
        },
        TIMEOUT_MS,
    );
});
