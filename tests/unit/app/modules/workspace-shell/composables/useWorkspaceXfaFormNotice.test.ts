import {deflateSync} from 'node:zlib';
import type {IPdfConformanceProfile} from '@contracts/pdfConformance';
import type {TDocumentRef} from '@contracts/documentRef';
import type {IDocumentRevisionInfo, TDocumentRevisionToken} from '@contracts/documentRevision';
import type {IPdfDocument} from '@app/types/pdfDocument';
import type {TPdfDocumentAnnotations} from '@app/modules/pdf-viewer/public';
import type {useMetadataSession} from '@app/modules/workspace-shell/composables/useMetadataSession';
import {describe, expect, it, vi, afterEach} from 'vitest';
import {effectScope, nextTick, ref, shallowRef} from 'vue';
import {createPdfConformanceProfile} from '@pdf-core/pdfConformanceHelpers';
import {requireDocumentRef} from '@contracts/documentRef';
import {cast} from '@tests/helpers/cast';

const mocks = vi.hoisted(() => ({
    presentNoticeToast: vi.fn(),
    presentFailureToast: vi.fn(),
    toastAdd: vi.fn(),
    toastRemove: vi.fn(),
    onDocumentRevisionChanged: vi.fn(() => () => undefined),
    getDocumentRevision: vi.fn(async () => null),
    statFile: vi.fn<(path: string) => Promise<{size: number}>>(async () => {
        throw new Error('statFile not stubbed');
    }),
    readFileRange: vi.fn<(path: string, offset: number, length: number) => Promise<Uint8Array>>(async () => {
        throw new Error('readFileRange not stubbed');
    }),
}));

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string) => key,
    }),
}));

vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({
        presentNoticeToast: mocks.presentNoticeToast,
        presentFailureToast: mocks.presentFailureToast,
    }),
}));

vi.mock('@app/utils/platformDocuments', () => ({
    getDocumentFilesCapability: () => ({
        getDocumentRevision: mocks.getDocumentRevision,
        onDocumentRevisionChanged: mocks.onDocumentRevisionChanged,
        replaceWorkingCopyFromPath: vi.fn(),
        statFile: (path: string) => mocks.statFile(path),
        readFileRange: (path: string, offset: number, length: number) => mocks.readFileRange(path, offset, length),
    }),
}));

vi.mock('@app/modules/ocr-panel/public/runtime', () => ({
    useOcrPopupPresenter: () => ({}),
}));

vi.stubGlobal('useToast', () => ({
    add: mocks.toastAdd,
    remove: mocks.toastRemove,
}));

import {
    readPdfCatalogNeedsRendering,
    readPdfDocumentHasAcroFormFields,
    resolveXfaFormNoticeKind,
    useWorkspaceDocumentLifecycleEffects,
} from '@app/modules/workspace-shell/composables/useWorkspaceDocumentLifecycleEffects';

function createMockPdfDocument(isAcroFormPresent: boolean, needsRendering?: boolean): IPdfDocument {
    return cast<IPdfDocument>({
        numPages: 1,
        loadingTask: {destroy: vi.fn(async () => undefined)},
        getPage: vi.fn(),
        getPageLabels: vi.fn(async () => null),
        getDestination: vi.fn(async () => null),
        getPageIndex: vi.fn(async () => 0),
        cleanup: vi.fn(async () => undefined),
        getMetadata: vi.fn(async () => ({
            info: {
                IsAcroFormPresent: isAcroFormPresent,
                IsXFAPresent: true,
                ...(needsRendering === undefined ? {} : {NeedsRendering: needsRendering}),
            },
        })),
    });
}

function buildMinimalXfaPdfBytes(needsRendering: boolean): Uint8Array {
    const catalog = `1 0 obj\n<< /Type /Catalog /Pages 2 0 R${needsRendering ? ' /NeedsRendering true' : ''} /AcroForm << /Fields [4 0 R] /XFA 5 0 R >> >>\nendobj\n`;
    const pages = '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n';
    const page = '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n';
    const header = '%PDF-1.7\n';
    const off1 = header.length;
    const off2 = off1 + catalog.length;
    const off3 = off2 + pages.length;
    const xrefOffset = off3 + page.length;
    const pad = (n: number) => String(n).padStart(10, '0');
    const xref =
        `xref\n0 4\n0000000000 65535 f \n${pad(off1)} 00000 n \n${pad(off2)} 00000 n \n${pad(off3)} 00000 n \n` +
        `trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return new TextEncoder().encode(`${header}${catalog}${pages}${page}${xref}`);
}

function stubPdfBytesOnDisk(bytes: Uint8Array) {
    mocks.statFile.mockImplementation(async () => ({size: bytes.byteLength}));
    mocks.readFileRange.mockImplementation(async (_path, offset, length) => bytes.subarray(offset, offset + length));
}

function createProfile(overrides: Partial<Pick<IPdfConformanceProfile, 'hasXfa' | 'hasAcroForm'>>): IPdfConformanceProfile {
    return createPdfConformanceProfile({
        isSigned: false,
        isEncrypted: false,
        isTagged: false,
        hasAcroForm: overrides.hasAcroForm ?? false,
        hasXfa: overrides.hasXfa ?? false,
    });
}

function mountLifecycleWithXfa(options: {
    workingCopyPath: TDocumentRef | null;
    profile: IPdfConformanceProfile | null;
    pdfDocument: IPdfDocument | null;
}) {
    const workingCopyPath = ref<TDocumentRef | null>(options.workingCopyPath);
    const pdfConformanceProfile = ref<IPdfConformanceProfile | null>(options.profile);
    const pdfDocument = shallowRef<IPdfDocument | null>(options.pdfDocument);
    const scope = effectScope();

    scope.run(() => {
        useWorkspaceDocumentLifecycleEffects({
            documentAnnotations: cast<TPdfDocumentAnnotations>({}),
            metadata: cast<ReturnType<typeof useMetadataSession>>({
                bookmarkState: {
                    bookmarkItems: ref(null),
                    bookmarksDirty: ref(false),
                    bookmarkEditMode: ref(false),
                },
                pageLabelState: {
                    pageLabels: ref(null),
                    pageLabelRanges: ref([]),
                    pageLabelsDirty: ref(false),
                },
                consumePreservedSourceReloadMetadata: vi.fn(() => false),
                runWithPreservedMetadataReload: vi.fn((fn: () => Promise<unknown>) => fn()),
            }),
            documentRevisionInfo: ref<IDocumentRevisionInfo | null>(null),
            documentRevisionToken: ref<TDocumentRevisionToken | null>(null),
            pdfConformanceProfile,
            pdfDocument,
            views: {
                viewPorts: ref(new Map()),
                prepareReload: vi.fn(),
            },
            pdfSrc: ref(null),
            totalPages: ref(1),
            workingCopyPath,
            pdfError: ref(null),
            clearViews: vi.fn(),
            annotationComments: ref([]),
            annotationActiveCommentStableKey: ref(null),
            annotationEditorState: ref({
                isEditing: false,
                isEmpty: true,
                hasSomethingToUndo: false,
                hasSomethingToRedo: false,
                hasSelectedEditor: false,
            }),
            resetAnnotationTracking: vi.fn(),
            resetSearchCache: vi.fn(),
            closeSearch: vi.fn(),
            closeContextMenus: vi.fn(),
            closeAllAnnotationNotes: vi.fn(),
            ocrCurrentPage: () => 1,
            isBusy: ref(false),
            clearOcrCache: vi.fn(),
            ensureHistoryBaselineForMutation: vi.fn(async () => true),
            reloadWorkingCopyIntoHistory: vi.fn(async () => null),
        });
    });

    return {
        workingCopyPath,
        pdfConformanceProfile,
        pdfDocument,
        stop: () => scope.stop(),
    };
}

async function flushAsync() {
    for (let i = 0; i < 6; i += 1) {
        await nextTick();
        await Promise.resolve();
    }
}

afterEach(() => {
    vi.clearAllMocks();
});

describe('resolveXfaFormNoticeKind', () => {
    it('classifies pure XFA forms when /Fields is absent or /NeedsRendering is true', () => {
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: true,
                hasAcroFormFields: false,
            }),
        ).toBe('pure');
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: true,
                hasAcroFormFields: true,
                needsRendering: true,
            }),
        ).toBe('pure');
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: false,
                hasAcroFormFields: null,
            }),
        ).toBe('pure');
    });

    it('classifies hybrid XFA+AcroForm documents without claiming AcroForm fields are missing', () => {
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: true,
                hasAcroForm: true,
                hasAcroFormFields: true,
                needsRendering: false,
            }),
        ).toBe('hybrid');
    });

    it('returns null when structural hasXfa is false (including /XFA null after L-50)', () => {
        expect(
            resolveXfaFormNoticeKind({
                hasXfa: false,
                hasAcroForm: true,
                hasAcroFormFields: true,
            }),
        ).toBeNull();
        expect(resolveXfaFormNoticeKind(null)).toBeNull();
    });
});

describe('readPdfDocumentHasAcroFormFields', () => {
    it('reads IsAcroFormPresent from PDF.js metadata when available', async () => {
        expect(await readPdfDocumentHasAcroFormFields(createMockPdfDocument(false))).toBe(false);
        expect(await readPdfDocumentHasAcroFormFields(createMockPdfDocument(true))).toBe(true);
        expect(await readPdfDocumentHasAcroFormFields(null)).toBeNull();
    });
});

describe('useWorkspaceDocumentLifecycleEffects XFA notice', () => {
    it('shows the pure XFA warning notice once for a pure XFA document and dismisses it on close', async () => {
        const path = requireDocumentRef('/tmp/xfa.pdf');
        const harness = mountLifecycleWithXfa({
            workingCopyPath: path,
            profile: createProfile({hasXfa: true, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(false),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaFormUnsupportedDescription',
                duration: Number.POSITIVE_INFINITY,
                progress: false,
            }),
        );
        const firstToastId = mocks.presentNoticeToast.mock.calls[0]?.[0]?.id;
        expect(typeof firstToastId).toBe('string');

        // Closing the document removes the notice toast.
        harness.workingCopyPath.value = null;
        harness.pdfConformanceProfile.value = null;
        await flushAsync();
        expect(mocks.toastRemove).toHaveBeenCalledWith(firstToastId);

        // Reopening gets a fresh toast ID so the toaster's removed-id filter never drops it.
        harness.workingCopyPath.value = path;
        harness.pdfConformanceProfile.value = createProfile({hasXfa: true, hasAcroForm: true});
        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(2);
        const secondToastId = mocks.presentNoticeToast.mock.calls[1]?.[0]?.id;
        expect(secondToastId).not.toBe(firstToastId);

        harness.stop();
    });

    it('shows the hybrid XFA warning notice when AcroForm fields are present', async () => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/hybrid-xfa.pdf'),
            profile: createProfile({hasXfa: true, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaHybridFormUnsupportedDescription',
            }),
        );

        harness.stop();
    });

    it('shows the pure XFA warning notice when catalog /NeedsRendering is true even if IsAcroFormPresent is true', async () => {
        stubPdfBytesOnDisk(buildMinimalXfaPdfBytes(true));
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/needs-rendering-xfa.pdf'),
            profile: createProfile({hasXfa: true, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaFormUnsupportedDescription',
            }),
        );

        harness.stop();
    });

    it('shows the pure XFA warning notice when metadata.info.NeedsRendering is true even if IsAcroFormPresent is true', async () => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/metadata-needs-rendering-xfa.pdf'),
            profile: createProfile({hasXfa: true, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(true, true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).toHaveBeenCalledTimes(1);
        expect(mocks.presentNoticeToast).toHaveBeenCalledWith(
            expect.objectContaining({
                tone: 'warning',
                title: 'errors.file.xfaFormUnsupportedTitle',
                description: 'errors.file.xfaFormUnsupportedDescription',
            }),
        );

        harness.stop();
    });

    it('shows no notice when structural hasXfa is false (such as /XFA null)', async () => {
        const harness = mountLifecycleWithXfa({
            workingCopyPath: requireDocumentRef('/tmp/xfa-null.pdf'),
            profile: createProfile({hasXfa: false, hasAcroForm: true}),
            pdfDocument: createMockPdfDocument(true),
        });

        await flushAsync();
        expect(mocks.presentNoticeToast).not.toHaveBeenCalled();

        harness.stop();
    });

    it('reads compressed /ObjStm catalog /NeedsRendering true via bounded xref-stream range reads on >2 MiB PDFs', async () => {
        const enc = (text: string) => new TextEncoder().encode(text);
        const concat = (parts: Uint8Array[]) => {
            const total = parts.reduce((sum, part) => sum + part.byteLength, 0);
            const out = new Uint8Array(total);
            let pos = 0;
            for (const part of parts) {
                out.set(part, pos);
                pos += part.byteLength;
            }
            return out;
        };
        const buildLargeCompressedCatalogPdf = (indirectNeedsRendering: boolean) => {
            const header = enc('%PDF-1.7\n%\xff\xff\xff\xff\n');
            // Object 2: >2.2 MiB padded dummy stream so the whole file exceeds PDF_CATALOG_FULL_FALLBACK_MAX_BYTES (2 MiB).
            const paddingBytes = new Uint8Array(2_300_000);
            paddingBytes.fill(0x20);
            const obj2 = concat([
                enc(`2 0 obj\n<< /Length ${paddingBytes.byteLength} >>\nstream\n`),
                paddingBytes,
                enc('\nendstream\nendobj\n'),
            ]);
            // Object 3: FlateDecode /ObjStm containing object 1 (Catalog) and optionally object 6 (indirect bool `true`).
            const catalogDict = indirectNeedsRendering
                ? '<< /Type /Catalog /Pages 4 0 R /NeedsRendering 6 0 R /AcroForm << /Fields [5 0 R] /XFA 7 0 R >> >>'
                : '<< /Type /Catalog /Pages 4 0 R /NeedsRendering true /AcroForm << /Fields [5 0 R] /XFA 7 0 R >> >>';
            const objStmHeader = indirectNeedsRendering ? `1 0 6 ${catalogDict.length + 1} ` : '1 0 ';
            const objStmBody = indirectNeedsRendering ? `${objStmHeader}${catalogDict} true` : `${objStmHeader}${catalogDict}`;
            const objStmCompressed = new Uint8Array(deflateSync(enc(objStmBody)));
            const obj3 = concat([
                enc(
                    `3 0 obj\n<< /Type /ObjStm /N ${indirectNeedsRendering ? 2 : 1} /First ${objStmHeader.length} /Filter /FlateDecode /Length ${objStmCompressed.byteLength} >>\nstream\n`,
                ),
                objStmCompressed,
                enc('\nendstream\nendobj\n'),
            ]);

            const off2 = header.byteLength;
            const off3 = off2 + obj2.byteLength;
            const xrefOffset = off3 + obj3.byteLength;

            // Build /Type /XRef stream with /W [1 4 1] and PNG Up predictor (/Predictor 12 /Columns 6).
            const writeU32BE = (buf: Uint8Array, offset: number, value: number) => {
                buf[offset] = (value >>> 24) & 0xff;
                buf[offset + 1] = (value >>> 16) & 0xff;
                buf[offset + 2] = (value >>> 8) & 0xff;
                buf[offset + 3] = value & 0xff;
            };
            const rowCount = indirectNeedsRendering ? 8 : 5;
            const rawRows = new Uint8Array(rowCount * 6);
            const setRow = (objNum: number, type: number, f2: number, f3: number) => {
                const o = objNum * 6;
                rawRows[o] = type;
                writeU32BE(rawRows, o + 1, f2);
                rawRows[o + 5] = f3;
            };
            setRow(0, 0, 0, 255);
            setRow(1, 2, 3, 0); // Catalog compressed in ObjStm 3 at index 0
            setRow(2, 1, off2, 0);
            setRow(3, 1, off3, 0); // ObjStm 3 at off3
            setRow(4, 1, xrefOffset, 0);
            if (indirectNeedsRendering) {
                setRow(6, 2, 3, 1); // Indirect /NeedsRendering true compressed in ObjStm 3 at index 1
            }
            // Encode PNG Up predictor (filter byte 2 per row).
            const predicted = new Uint8Array(rowCount * 7);
            for (let row = 0; row < rowCount; row += 1) {
                predicted[row * 7] = 2;
                for (let col = 0; col < 6; col += 1) {
                    const cur = rawRows[row * 6 + col]!;
                    const up = row > 0 ? rawRows[(row - 1) * 6 + col]! : 0;
                    predicted[row * 7 + 1 + col] = (cur - up) & 0xff;
                }
            }
            const xrefCompressed = new Uint8Array(deflateSync(predicted));
            const objXref = concat([
                enc(
                    `${rowCount} 0 obj\n<< /Type /XRef /Size ${rowCount} /Root 1 0 R /W [1 4 1] /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 6 >> /Length ${xrefCompressed.byteLength} >>\nstream\n`,
                ),
                xrefCompressed,
                enc(`\nendstream\nendobj\nstartxref\n${xrefOffset}\n%%EOF\n`),
            ]);
            return concat([header, obj2, obj3, objXref]);
        };

        for (const indirect of [false, true]) {
            const pdfBytes = buildLargeCompressedCatalogPdf(indirect);
            expect(pdfBytes.byteLength).toBeGreaterThan(2 * 1024 * 1024);
            const readLengths: number[] = [];
            const needsRendering = await readPdfCatalogNeedsRendering(
                {
                    statFile: async () => ({size: pdfBytes.byteLength}),
                    readFileRange: async (_path, offset, length) => {
                        readLengths.push(length);
                        return pdfBytes.subarray(offset, offset + length);
                    },
                },
                requireDocumentRef('/tmp/large-objstm-xfa.pdf'),
            );
            expect(needsRendering).toBe(true);
            // Must never fall back to reading the entire >2 MiB file.
            expect(Math.max(...readLengths)).toBeLessThanOrEqual(64 * 1024);

            stubPdfBytesOnDisk(pdfBytes);
            const harness = mountLifecycleWithXfa({
                workingCopyPath: requireDocumentRef(`/tmp/large-objstm-xfa-${String(indirect)}.pdf`),
                profile: createProfile({hasXfa: true, hasAcroForm: true}),
                pdfDocument: createMockPdfDocument(true),
            });
            await vi.waitFor(() => {
                expect(mocks.presentNoticeToast).toHaveBeenLastCalledWith(
                    expect.objectContaining({
                        tone: 'warning',
                        title: 'errors.file.xfaFormUnsupportedTitle',
                        description: 'errors.file.xfaFormUnsupportedDescription',
                    }),
                );
            });
            harness.stop();
        }
    });
});
