import { createHash, randomUUID } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { computed, ref, shallowRef, type Ref } from 'vue';
import type { TOpenPath } from '@electron/file-access/openPathCapabilities';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { isQpdfSuccessExitCode, QPDF_SUCCESS_EXIT_CODES } from '@pdf-core/qpdfCommands';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runDesktopQpdfWasm, shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import type { TDesktopPageOpsMutations } from '@contracts/desktopPdfPageOps';
import { analyzePdfConformancePath } from '@electron/features/documents/main/pdfConformancePathAnalysis';
import type { IDocumentSessionState } from '@app/modules/workspace-shell/composables/document-session/documentSessionState';
import { createDocumentConformance } from '@app/modules/workspace-shell/composables/document-session/createDocumentConformance';
import { createDocumentPersistence } from '@app/modules/workspace-shell/composables/document-session/createDocumentPersistence';
import { BrowserDocumentStore } from '@app/platform/browserDocumentStore';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { MemoryStorage } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import type { TTranslateFn } from '@i18n-app';
import type * as TBrowserDocumentStore from '@app/platform/browserDocumentStore';
import type * as TBrowserWindowTabs from '@app/platform/browserWindowTabs';

const TIMEOUT_MS = 120_000;

let tempRoot = '';
let testStoreRoot = '';
let uninstallPageOpsQpdfLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
});

afterAll(async () => {
    await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});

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
    browserStore: { current: null as BrowserDocumentStore | null },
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
vi.mock('@app/platform/browserDocumentStore', async (importOriginal) => {
    const actual = await importOriginal<typeof TBrowserDocumentStore>();
    return {
        ...actual,
        get browserDocumentStore() {
            platformMocks.browserStore.current ??= new actual.BrowserDocumentStore();
            return platformMocks.browserStore.current;
        },
    };
});
vi.mock('@app/platform/browserWindowTabs', async (importOriginal) => ({
    ...(await importOriginal<typeof TBrowserWindowTabs>()),
    reserveBrowserDocumentWorkingCopy: async (fileName: string) => {
        const { createBrowserDocumentRef } = await import('@app/platform/browser/browserDocumentRefs');
        return createBrowserDocumentRef(fileName);
    },
    retireBrowserDocumentWorkingCopy: async () => {},
}));

const store = await import('@electron/file-access/documentStore');
const { openFileAsDocument } = await import('@electron/features/documents/main/documentWorkingCopyHandlers');
const { savePdfAs } = await import('@electron/features/documents/main/documentSave.service');
const { getAppTempDirPath } = await import('@electron/utils/appTempDir');
const { resetPathValidatorCachesForTests } = await import('@electron/utils/pathValidator');
const { openDocumentPaths } = await import('@app/platform/browser-api/browserWorkingCopyService');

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
        [5, '<< /Length 44 >>\nstream\nBT /F1 12 Tf 72 720 Td (Signed test PDF) Tj ET\nendstream'],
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
            // Re-point catalog /ViewerPreferences to 6 0 R when objects 6/7 are omitted.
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

/**
 * Installs a Worker bridge backed by the real `evb-pdf-page-ops.wasm` (via
 * `tryRunBrowserPageOpsWithWasm`) and real `evb-qpdf.wasm` (via `runDesktopQpdfWasm`)
 * so `openDocumentPaths` and `probeBrowserPdfSignedOrInconclusive` execute the
 * exact browser worker protocol on real engines inside Node Vitest.
 */
async function installRealBrowserEngineWorkers(scratchDir: string) {
    const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    const { readPdfConformance } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(Uint8Array.from(wasmBytes).buffer)),
    );

    const qpdfCommands: string[] = [];
    const controls = { failConformanceRepair: false };

    class RealBridgeWorker extends EventTarget {
        private readonly kind: 'qpdf' | 'page-ops';

        public constructor(url: URL | string) {
            super();
            const href = String(url);
            this.kind = href.includes('browserQpdfEngine') ? 'qpdf' : 'page-ops';
        }

        public postMessage(message: { id?: number; type?: string; payload?: Record<string, unknown> }) {
            if (typeof message.id !== 'number' || typeof message.type !== 'string' || !message.payload) {
                return;
            }
            const { id, type, payload } = message;
            if (this.kind === 'qpdf' && type === 'run') {
                const command = String(payload.command);
                qpdfCommands.push(command);
                void (async () => {
                    try {
                        if (command === 'conformance-repair' && controls.failConformanceRepair) {
                            this.dispatchEvent(
                                new MessageEvent('message', {
                                    data: {
                                        id,
                                        ok: true,
                                        type,
                                        data: { exitCode: 2, stdout: '', stderr: 'injected repair failure', output: null },
                                    },
                                }),
                            );
                            return;
                        }
                        const rawInput = payload.input as Uint8Array | Blob;
                        const bytes = rawInput instanceof Blob ? new Uint8Array(await rawInput.arrayBuffer()) : rawInput;
                        const inPath = join(scratchDir, `qpdf-in-${randomUUID()}.pdf`);
                        const outPath = join(scratchDir, `qpdf-out-${randomUUID()}.pdf`);
                        await writeFile(inPath, bytes);
                        const run = await runDesktopQpdfWasm({
                            command: command === 'conformance-repair' ? 'conformance-repair' : 'rewrite',
                            inputPath: inPath,
                            outputPath: outPath,
                        }, {
                            timeoutMs: TIMEOUT_MS,
                            allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                            commandLabel: `qpdf(${command})`,
                        });
                        const output = isQpdfSuccessExitCode(run.exitCode) ? new Uint8Array(await readFile(outPath)) : null;
                        this.dispatchEvent(
                            new MessageEvent('message', {
                                data: {
                                    id,
                                    ok: true,
                                    type,
                                    data: { exitCode: run.exitCode, stdout: run.stdout, stderr: run.stderr, output },
                                },
                            }),
                        );
                    } catch (error) {
                        this.dispatchEvent(
                            new MessageEvent('message', {
                                data: { id, ok: false, error: error instanceof Error ? error.message : String(error) },
                            }),
                        );
                    }
                })();
                return;
            }

            void (async () => {
                try {
                    const data =
                        type === 'conformance'
                            ? await readPdfConformance(payload.source as Blob)
                            : await tryRunBrowserPageOpsWithWasm(type as never, payload as never);
                    this.dispatchEvent(new MessageEvent('message', { data: { id, ok: true, type, data } }));
                } catch (error) {
                    const code =
                        typeof error === 'object' && error !== null && typeof Reflect.get(error, 'code') === 'string'
                            ? (Reflect.get(error, 'code') as string)
                            : 'native-failure';
                    const messageText = error instanceof Error ? error.message : String(error);
                    this.dispatchEvent(
                        new MessageEvent('message', {
                            data: {
                                id,
                                ok: false,
                                error: messageText,
                                errorEnvelope: { code, message: messageText },
                            },
                        }),
                    );
                }
            })();
        }

        public terminate() {}
    }

    vi.stubGlobal('Worker', RealBridgeWorker);
    return { qpdfCommands, controls };
}

describe('WS-08a signed-original publication safety across desktop and browser open-time repair/decrypt', () => {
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
        platformMocks.browserStore.current = new BrowserDocumentStore();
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
        await Promise.all(platformMocks.browserStore.current?.openEntries().map((entry) => entry.doc?.close()) ?? []);
        await store.setDocumentStoreRootForTests(null);
        resetPathValidatorCachesForTests();
        await rm(testStoreRoot, { recursive: true, force: true });
        await rm(tempRoot, { recursive: true, force: true });
    });

    afterAll(() => {
        shutdownQpdfWasmWorkers();
        shutdownPdfPageOpsWorkers();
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

            // Encrypt the signed healthy fixture using real evb-qpdf.wasm.
            await runDesktopQpdfWasm({ command: 'fixture-encrypt', userPassword: 'userpass', ownerPassword: 'ownerpass', revision: 6, inputPath: signedHealthyPath, outputPath: signedEncryptedPath }, {
                timeoutMs: TIMEOUT_MS,
                allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                commandLabel: 'qpdf(test-encrypt-signed)',
            });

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
            const pageOpsPath = resolveNativePageOpsPath();
            expect(pageOpsPath).not.toBeNull();
            const appendedSignedPath = join(tempRoot, 'signed-healthy-appended.pdf');
            await writeFile(appendedSignedPath, signedHealthyBytes);
            await runDesktopPageOpsWasm(
                pageOpsPath!,
                {
                    kind: 'saveMutations',
                    inputPath: appendedSignedPath,
                    outputPath: appendedSignedPath,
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
                    } as TDesktopPageOpsMutations,
                    modifiedAt: 'D:20261202120000Z',
                    mode: 'in-place',
                },
                { timeoutMs: TIMEOUT_MS },
            );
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

    it(
        'enforces structural parity across browser openDocumentPaths using real page-ops and qpdf WASM engines',
        async () => {
            const signedDamagedBytes = await buildPdfFixture(tempRoot, { signed: true, damagedXref: true, keyPath, certPath });
            const signedHealthyBytes = await buildPdfFixture(tempRoot, { signed: true, damagedXref: false, keyPath, certPath });
            const unsignedDamagedBytes = await buildPdfFixture(tempRoot, { signed: false, damagedXref: true });
            const signedHealthyPath = join(tempRoot, 'browser-signed-healthy.pdf');
            const signedEncryptedPath = join(tempRoot, 'browser-signed-encrypted.pdf');
            await writeFile(signedHealthyPath, signedHealthyBytes);
            await runDesktopQpdfWasm({ command: 'fixture-encrypt', userPassword: 'userpass', ownerPassword: 'ownerpass', revision: 6, inputPath: signedHealthyPath, outputPath: signedEncryptedPath }, {
                timeoutMs: TIMEOUT_MS,
                allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                commandLabel: 'qpdf(test-browser-encrypt-signed)',
            });
            const signedEncryptedBytes = new Uint8Array(await readFile(signedEncryptedPath));

            const { qpdfCommands, controls } = await installRealBrowserEngineWorkers(tempRoot);
            const browserStore = platformMocks.browserStore.current!;
            const sourceOpts = { mimeType: 'application/pdf', kind: 'source', saveKind: 'pdf' } as const;

            // (a) Browser: signed + damaged xref -> rewrite + conformance-repair probe -> requiresSaveAsOnFirstSave=true.
            const signedDamagedRef = await browserStore.createStoredDocument('signed-damaged.pdf', signedDamagedBytes, sourceOpts);
            const signedDamagedOpen = await openDocumentPaths([signedDamagedRef]);
            expect(signedDamagedOpen).toMatchObject({
                kind: 'pdf',
                originalPath: signedDamagedRef,
                requiresSaveAsOnFirstSave: true,
            });
            expect(qpdfCommands).toContain('rewrite');
            expect(qpdfCommands).toContain('conformance-repair');
            expect(sha256(await browserStore.read(signedDamagedRef))).toBe(sha256(signedDamagedBytes));

            // (b) Browser: signed + healthy xref -> appendable (not rewritten) -> requiresSaveAsOnFirstSave omitted.
            qpdfCommands.length = 0;
            const signedHealthyRef = await browserStore.createStoredDocument('signed-healthy.pdf', signedHealthyBytes, sourceOpts);
            const signedHealthyOpen = await openDocumentPaths([signedHealthyRef]);
            expect(signedHealthyOpen).toMatchObject({
                kind: 'pdf',
                originalPath: signedHealthyRef,
            });
            expect(signedHealthyOpen).not.toHaveProperty('requiresSaveAsOnFirstSave');
            expect(qpdfCommands).toEqual([]);

            // (c) Browser: unsigned + damaged xref -> rewrite + conformance-repair probes isSigned=false -> requiresSaveAsOnFirstSave omitted.
            qpdfCommands.length = 0;
            const unsignedDamagedRef = await browserStore.createStoredDocument('unsigned-damaged.pdf', unsignedDamagedBytes, sourceOpts);
            const unsignedDamagedOpen = await openDocumentPaths([unsignedDamagedRef]);
            expect(unsignedDamagedOpen).toMatchObject({
                kind: 'pdf',
                originalPath: unsignedDamagedRef,
            });
            expect(unsignedDamagedOpen).not.toHaveProperty('requiresSaveAsOnFirstSave');
            expect(qpdfCommands).toEqual(['rewrite', 'conformance-repair']);

            // (e) Browser: signed + encrypted -> decrypted -> probes decrypted bytes -> wasEncrypted + requiresSaveAsOnFirstSave=true.
            qpdfCommands.length = 0;
            const signedEncryptedRef = await browserStore.createStoredDocument('signed-encrypted.pdf', signedEncryptedBytes, sourceOpts);
            const signedEncryptedOpen = await openDocumentPaths([signedEncryptedRef], undefined, { password: 'userpass' });
            expect(signedEncryptedOpen).toMatchObject({
                kind: 'pdf',
                originalPath: signedEncryptedRef,
                wasEncrypted: true,
                requiresSaveAsOnFirstSave: true,
            });

            // (d) Browser: inconclusive probe (conformance-repair fails on damaged unsigned PDF) -> fail-closed requiresSaveAsOnFirstSave=true.
            controls.failConformanceRepair = true;
            const inconclusiveRef = await browserStore.createStoredDocument('inconclusive-damaged.pdf', unsignedDamagedBytes, sourceOpts);
            const inconclusiveOpen = await openDocumentPaths([inconclusiveRef]);
            expect(inconclusiveOpen).toMatchObject({
                kind: 'pdf',
                originalPath: inconclusiveRef,
                requiresSaveAsOnFirstSave: true,
            });
        },
        TIMEOUT_MS,
    );
});
