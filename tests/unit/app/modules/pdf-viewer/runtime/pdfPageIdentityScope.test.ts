// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts } from 'pdf-lib';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { compileWasmBinary, openDocument } from 'evb-pdf-rs';
import {
    allocatePdfPageIdentityScope,
    ensurePdfPageIdentityScope,
    formatPdfAnnotationDomId,
    formatPdfMarkedContentDomId,
    formatPdfStructNodeDomId,
    normalizeLegacyAnnotationLeafId,
    pdfViewerDomClasses,
    pdfViewerDomSelectors,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import {
    clearTextLayerTextMapping,
    createTextLayerRangeForSearchOccurrence,
    getCachedTextLayerIndex,
} from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightDom';
import {
    destroyPdfAnnotationLayer,
    renderPdfAnnotationLayer,
    type IRenderablePdfAnnotation,
} from '@app/modules/pdf-viewer/runtime/rendering/createPdfAnnotationLayer';
import { createPdfStructTreeLayer, type IPdfStructTreeNode } from '@app/modules/pdf-viewer/runtime/rendering/createPdfStructTreeLayer';
import { usePdfAnnotationLayerRenderer } from '@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer';
import { usePdfTextLayerRenderer } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer';
import type { IPdfPage, IPdfTextContent } from '@app/types/pdfDocument';
import type { IPdfLinkService } from '@app/types/pdfLinkService';
import { cast } from '@tests/helpers/cast';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const platformApi = createElectronPlatformApiFixture();
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, unknown>) => {
            if (key === 'annotations.externalLink') {
                return `Link to ${String(params?.url ?? '')}`;
            }
            if (key === 'annotations.internalLink') {
                return 'Link to another place in this document';
            }
            return key;
        },
    }),
}));

const REPO_ROOT = resolve(import.meta.dirname, '../../../../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-reader.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');
const TAGGED_TABLE_FIXTURE = resolve(REPO_ROOT, 'tests/fixtures/pdf-text/tagged-prose-table.pdf');
const LAYERS_AND_TAGS_FIXTURE = resolve(REPO_ROOT, 'tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf');

let readerWasm: WebAssembly.Module;
let tileWasm: WebAssembly.Module;

interface IDomIdAuditResult {
    readonly duplicateIds: string[];
    readonly crossPaneRefs: string[];
    readonly danglingRefs: string[];
    readonly resolvedOwnPaneRefs: number;
    readonly structTreeFocusableCount: number;
}

function auditScopedIdRefs(panes: readonly HTMLElement[]): IDomIdAuditResult {
    const idElements = new Map<string, HTMLElement[]>();
    for (const element of document.querySelectorAll<HTMLElement>('[id]')) {
        const list = idElements.get(element.id) ?? [];
        list.push(element);
        idElements.set(element.id, list);
    }

    const duplicateIds = Array.from(idElements.entries())
        .filter(([, elements]) => elements.length > 1)
        .map(([id]) => id);
    const crossPaneRefs: string[] = [];
    const danglingRefs: string[] = [];
    let resolvedOwnPaneRefs = 0;
    let structTreeFocusableCount = 0;

    for (const pane of panes) {
        structTreeFocusableCount += pane.querySelectorAll('.structTree [tabindex]').length;
        for (const element of pane.querySelectorAll<HTMLElement>('[aria-owns], [aria-describedby]')) {
            for (const attr of ['aria-owns', 'aria-describedby'] as const) {
                const raw = element.getAttribute(attr);
                if (!raw) {
                    continue;
                }
                for (const refId of raw.split(/\s+/u).filter(Boolean)) {
                    const targets = idElements.get(refId) ?? [];
                    if (targets.length === 0) {
                        danglingRefs.push(`${attr}=${refId}`);
                        continue;
                    }
                    const target = targets[0]!;
                    if (targets.length > 1 || !pane.contains(target)) {
                        crossPaneRefs.push(`${attr}=${refId}`);
                    } else {
                        resolvedOwnPaneRefs += 1;
                    }
                }
            }
        }
    }

    return {
        duplicateIds,
        crossPaneRefs,
        danglingRefs,
        resolvedOwnPaneRefs,
        structTreeFocusableCount,
    };
}

function createMountedPageShell(pane: HTMLElement, pageNumber = 1) {
    const pageContainer = document.createElement('div');
    pageContainer.className = pdfViewerDomClasses.pageContainer;
    pageContainer.dataset.page = String(pageNumber);
    const renderLayer = document.createElement('div');
    renderLayer.className = 'page_canvas__render-layer';
    const textLayerDiv = document.createElement('div');
    textLayerDiv.className = pdfViewerDomClasses.textLayer;
    const annotationLayerDiv = document.createElement('div');
    annotationLayerDiv.className = pdfViewerDomClasses.annotationLayer;
    pageContainer.append(renderLayer, textLayerDiv, annotationLayerDiv);
    pane.append(pageContainer);
    return { pageContainer, renderLayer, textLayerDiv, annotationLayerDiv };
}

function createLinkService(): IPdfLinkService {
    return {
        pagesCount: 2,
        page: 1,
        rotation: 0,
        isInPresentationMode: false,
        externalLinkEnabled: true,
        goToDestination: vi.fn(async () => {}),
        goToPage: vi.fn(),
        goToXY: vi.fn(),
        addLinkAttributes: vi.fn((link, url) => {
            link.removeAttribute('href');
            link.setAttribute('role', 'link');
            link.setAttribute('tabindex', '0');
            link.dataset.href = url;
        }),
        getDestinationHash: () => '#',
        getAnchorUrl: () => '#',
        setHash: () => {},
        executeNamedAction: () => {},
        executeSetOCGState: () => {},
    };
}

async function createRustTaggedPdf(options: { label: string; linkUrl: string; includeMultipartLink?: boolean }): Promise<Uint8Array> {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const page = pdf.addPage([400, 300]);
    const ctx = pdf.context;

    const stream = ctx.flateStream(
        `/P <</MCID 0>> BDC BT /F1 12 Tf 40 250 Td (${options.label} Heading) Tj ET EMC\n` +
            `/Link <</MCID 1>> BDC BT /F1 12 Tf 40 210 Td (${options.label} Link Text) Tj ET EMC\n` +
            `/Figure <</MCID 2>> BDC BT /F1 12 Tf 40 160 Td (${options.label} Diagram) Tj ET EMC\n`,
    );
    page.node.set(PDFName.of('Contents'), ctx.register(stream));
    page.node.set(PDFName.of('Resources'), ctx.obj({ Font: ctx.obj({ F1: font.ref }) }));

    const linkAnnotRefA = ctx.register(
        ctx.obj({
            Type: 'Annot',
            Subtype: 'Link',
            Rect: [40, 200, 140, 220],
            A: { S: 'URI', URI: PDFString.of(options.linkUrl) },
            StructParent: 1,
        }),
    );
    const linkAnnotRefB = options.includeMultipartLink
        ? ctx.register(
              ctx.obj({
                  Type: 'Annot',
                  Subtype: 'Link',
                  Rect: [145, 200, 220, 220],
                  A: { S: 'URI', URI: PDFString.of(options.linkUrl) },
                  StructParent: 1,
              }),
          )
        : null;
    const widgetAnnotRef = ctx.register(
        ctx.obj({
            Type: 'Annot',
            Subtype: 'Widget',
            FT: PDFName.of('Tx'),
            T: PDFString.of('SubscriberName'),
            Rect: [40, 120, 180, 140],
            StructParent: 2,
        }),
    );
    const nonAnnotXObjectRef = ctx.register(
        ctx.flateStream('q 0 0 10 10 re f Q', {
            Type: 'XObject',
            Subtype: 'Form',
            BBox: [0, 0, 10, 10],
        }),
    );

    const annots = linkAnnotRefB ? [linkAnnotRefA, linkAnnotRefB, widgetAnnotRef] : [linkAnnotRefA, widgetAnnotRef];
    page.node.set(PDFName.of('Annots'), ctx.obj(annots));
    page.node.set(PDFName.of('StructParents'), PDFNumber.of(0));

    const pElem = ctx.obj({ Type: 'StructElem', S: 'P', Pg: page.ref, K: [0] });
    const pElemRef = ctx.register(pElem);

    const linkKids = [
        PDFNumber.of(1),
        ctx.obj({ Type: 'OBJR', Pg: page.ref, Obj: linkAnnotRefA }),
        ...(linkAnnotRefB ? [ctx.obj({ Type: 'OBJR', Pg: page.ref, Obj: linkAnnotRefB })] : []),
    ];
    const linkElem = ctx.obj({
        Type: 'StructElem',
        S: 'Link',
        Alt: PDFString.of(`${options.label} Reference Link`),
        Pg: page.ref,
        K: linkKids,
    });
    const linkElemRef = ctx.register(linkElem);

    const formElem = ctx.obj({
        Type: 'StructElem',
        S: 'Form',
        Alt: PDFString.of(`${options.label} Name Field`),
        Pg: page.ref,
        K: [ctx.obj({ Type: 'OBJR', Pg: page.ref, Obj: widgetAnnotRef })],
    });
    const formElemRef = ctx.register(formElem);

    const figureElem = ctx.obj({
        Type: 'StructElem',
        S: 'Figure',
        Alt: PDFString.of(`${options.label} Architecture Diagram`),
        Pg: page.ref,
        K: [PDFNumber.of(2), ctx.obj({ Type: 'OBJR', Pg: page.ref, Obj: nonAnnotXObjectRef })],
    });
    const figureElemRef = ctx.register(figureElem);

    const docElem = ctx.obj({
        Type: 'StructElem',
        S: 'Document',
        K: [pElemRef, linkElemRef, formElemRef, figureElemRef],
    });
    const docElemRef = ctx.register(docElem);
    pElem.set(PDFName.of('P'), docElemRef);
    linkElem.set(PDFName.of('P'), docElemRef);
    formElem.set(PDFName.of('P'), docElemRef);
    figureElem.set(PDFName.of('P'), docElemRef);

    const parentTreeRef = ctx.register(
        ctx.obj({
            Nums: [0, [pElemRef, linkElemRef, figureElemRef], 1, linkElemRef, 2, formElemRef],
        }),
    );
    const rootRef = ctx.register(ctx.obj({ Type: 'StructTreeRoot', K: [docElemRef], ParentTree: parentTreeRef }));
    docElem.set(PDFName.of('P'), rootRef);
    pdf.catalog.set(PDFName.of('StructTreeRoot'), rootRef);
    pdf.catalog.set(PDFName.of('MarkInfo'), ctx.obj({ Marked: true }));

    return pdf.save({ useObjectStreams: false });
}

describe('R05 mounted page identity scope for annotations and marked content', () => {
    beforeAll(async () => {
        [readerWasm, tileWasm] = await Promise.all([
            compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
            compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        ]);
    });

    afterEach(() => {
        document.body.replaceChildren();
        vi.restoreAllMocks();
        vi.mocked(platformApi.shell.openExternal).mockReset().mockResolvedValue(undefined);
    });

    it('mints strictly injective, collision-proof DOM IDs across namespaces and normalizes legacy prefix once only for annotations', async () => {
        const s1 = allocatePdfPageIdentityScope();
        const s2 = allocatePdfPageIdentityScope();

        // Separate namespaces never collide even with identical keys.
        const ids = [
            formatPdfAnnotationDomId(s1, 'mc_1'),
            formatPdfMarkedContentDomId(s1, 'mc_1'),
            formatPdfStructNodeDomId(s1, 1),
            formatPdfAnnotationDomId(s2, 'mc_1'),
            formatPdfMarkedContentDomId(s2, 'mc_1'),
            formatPdfAnnotationDomId(s1, 'a_b'),
            formatPdfAnnotationDomId(s1, 'a_5f_b'),
            formatPdfAnnotationDomId('1_an', 'x'),
            formatPdfAnnotationDomId('1', 'an_x'),
            formatPdfMarkedContentDomId('1_mc', 'x'),
            formatPdfMarkedContentDomId('1', 'mc_x'),
        ];
        expect(new Set(ids).size).toBe(ids.length);
        for (const id of ids) {
            expect(id).toMatch(/^evb_p[A-Za-z0-9_-]+$/u);
        }

        // Legacy prefix stripped at most once.
        expect(normalizeLegacyAnnotationLeafId('pdfjs_internal_id_10R')).toBe('10R');
        expect(normalizeLegacyAnnotationLeafId('10R')).toBe('10R');
        expect(normalizeLegacyAnnotationLeafId('pdfjs_internal_id_pdfjs_internal_id_10R')).toBe('pdfjs_internal_id_10R');
        expect(normalizeLegacyAnnotationLeafId('pdfjs_internal_id_')).toBeNull();

        // Content leaf starting with legacy prefix is NOT stripped, and non-annotation OBJR (`type: 'object'`) is NOT an annotation.
        const scope = allocatePdfPageIdentityScope();
        const tree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                { role: 'P', children: [{ type: 'content', id: 'pdfjs_internal_id_mc0' }] },
                {
                    role: 'Figure',
                    alt: 'Vector Form XObject',
                    children: [{ type: 'object', id: '9R' }],
                },
                {
                    role: 'Link',
                    alt: 'Unprefixed annotation leaf',
                    children: [{ type: 'annotation', id: '10R' }],
                },
            ],
        };
        const layer = createPdfStructTreeLayer({
            page: cast<IPdfPage>({ pageNumber: 1, getStructTree: vi.fn(async () => tree) }),
            identityScope: scope,
        });
        const dom = await layer.render();
        expect(dom).not.toBeNull();
        expect(
            dom!.querySelector(`[role="paragraph"][aria-owns="${formatPdfMarkedContentDomId(scope, 'pdfjs_internal_id_mc0')}"]`),
        ).not.toBeNull();
        const figure = dom!.querySelector('[role="figure"]');
        expect(figure?.getAttribute('aria-label')).toBe('Vector Form XObject');
        expect(figure?.querySelector('[aria-owns]')).toBeNull();
        expect(await layer.getAriaAttributes?.('9R', { enableLinkOwnership: true })).toBeNull();
        expect(await layer.getAriaAttributes?.('10R', { enableLinkOwnership: true })).toEqual(
            new Map([['aria-label', 'Unprefixed annotation leaf']]),
        );
    });

    it('detects unscoped duplicates, cross-pane resolution, and dangling references in the negative control', () => {
        const paneA = document.createElement('div');
        const paneB = document.createElement('div');
        paneA.innerHTML = '<span id="p5R_mc0">A</span><span aria-owns="p5R_mc0"></span>';
        paneB.innerHTML = '<span id="p5R_mc0">B</span><span aria-owns="p5R_mc0"></span><span aria-owns="missing_target"></span>';
        document.body.append(paneA, paneB);

        const audit = auditScopedIdRefs([paneA, paneB]);
        expect(audit.duplicateIds).toEqual(['p5R_mc0']);
        expect(audit.crossPaneRefs).toHaveLength(2);
        expect(audit.danglingRefs).toEqual(['aria-owns=missing_target']);
    });

    it('scopes real Rust-backed tagged PDFs cleanly across split panes, two documents reusing object IDs, and both mount orders', async () => {
        const docABytes = await createRustTaggedPdf({
            label: 'Alpha',
            linkUrl: 'https://example.com/alpha',
            includeMultipartLink: true,
        });
        const docBBytes = await createRustTaggedPdf({
            label: 'Beta',
            linkUrl: 'https://example.com/beta',
            includeMultipartLink: true,
        });
        const tableBytes = new Uint8Array(readFileSync(TAGGED_TABLE_FIXTURE));
        const figureBytes = new Uint8Array(readFileSync(LAYERS_AND_TAGS_FIXTURE));

        async function mountThroughRenderers(pane: HTMLElement, bytes: Uint8Array, mountOrder: 'text-first' | 'annotations-first') {
            const doc = await openDocument({ data: bytes, readerWasm, tileWasm });
            try {
                const rustPage = await doc.getPage(1);
                const viewport = createPdfPageViewport({ viewBox: rustPage.view, scale: 1, rotation: 0 });
                const [textContent, annotations, structTree] = await Promise.all([
                    rustPage.getTextContent({ includeMarkedContent: true }),
                    rustPage.getAnnotations(),
                    rustPage.getStructTree(),
                ]);
                const pageProxy = cast<IPdfPage>({
                    pageNumber: rustPage.pageNumber,
                    view: rustPage.view,
                    rotate: rustPage.rotate,
                    getTextContent: vi.fn(async () => textContent as unknown as IPdfTextContent),
                    getAnnotations: vi.fn(async () => annotations),
                    getStructTree: vi.fn(async () => structTree),
                });

                const shell = createMountedPageShell(pane, rustPage.pageNumber);
                const textRenderer = usePdfTextLayerRenderer({
                    searchPageMatches: new Map(),
                    currentSearchMatch: null,
                    workingCopyPath: null,
                    documentRevisionToken: null,
                });
                const navigateToDestination = vi.fn();
                const annotationRenderer = usePdfAnnotationLayerRenderer({
                    numPages: ref(1),
                    currentPage: ref(1),
                    pdfDocument: ref(cast({ annotationStorage: {} })),
                    navigateToDestination,
                });

                if (mountOrder === 'text-first') {
                    await textRenderer.renderTextLayer(pageProxy, shell.textLayerDiv, viewport, undefined, { eagerTextLayer: true });
                    await annotationRenderer.renderAnnotationLayer(pageProxy, shell.annotationLayerDiv, viewport, 1);
                    textRenderer.syncStructTreeAnnotationLinks(shell.textLayerDiv, shell.annotationLayerDiv);
                } else {
                    await annotationRenderer.renderAnnotationLayer(pageProxy, shell.annotationLayerDiv, viewport, 1);
                    await textRenderer.renderTextLayer(pageProxy, shell.textLayerDiv, viewport, undefined, { eagerTextLayer: true });
                }

                await vi.waitFor(() => {
                    const hasLink = shell.annotationLayerDiv.querySelector('.linkAnnotation a');
                    if (hasLink) {
                        expect(shell.renderLayer.querySelector('.structTree [role="link"]')).toBeNull();
                    }
                });

                return { shell, textRenderer, annotationRenderer, annotations, textContent, structTree };
            } finally {
                await (doc as { close?: () => Promise<void> }).close?.();
            }
        }

        // 1. Same Rust-backed tagged PDF in split panes, testing both mount orders.
        for (const order of ['text-first', 'annotations-first'] as const) {
            document.body.replaceChildren();
            const paneA = document.createElement('div');
            const paneB = document.createElement('div');
            document.body.append(paneA, paneB);

            const mountedA = await mountThroughRenderers(paneA, docABytes, order);
            const mountedB = await mountThroughRenderers(paneB, docABytes, order === 'text-first' ? 'annotations-first' : 'text-first');

            // Live Rust structure extraction now emits canonical unprefixed logical annotation IDs matching getAnnotations().
            const collectAnnotationLeafIds = (node: IPdfStructTreeNode | null | undefined): string[] => {
                if (!node?.children) {
                    return [];
                }
                const out: string[] = [];
                for (const child of node.children) {
                    if ('type' in child && child.type === 'annotation' && typeof child.id === 'string') {
                        out.push(child.id);
                    } else if ('role' in child) {
                        out.push(...collectAnnotationLeafIds(child));
                    }
                }
                return out;
            };
            const liveStructAnnotIds = collectAnnotationLeafIds(mountedA.structTree as IPdfStructTreeNode | null);
            expect(liveStructAnnotIds).toEqual(mountedA.annotations.map((annot) => annot.id));
            expect(liveStructAnnotIds.every((id) => !id.startsWith('pdfjs_internal_id_'))).toBe(true);

            const audit = auditScopedIdRefs([paneA, paneB]);
            expect(audit.duplicateIds).toEqual([]);
            expect(audit.crossPaneRefs).toEqual([]);
            expect(audit.danglingRefs).toEqual([]);
            expect(audit.resolvedOwnPaneRefs).toBeGreaterThanOrEqual(10);
            expect(audit.structTreeFocusableCount).toBe(0);

            // Multipart link: first anchor owns text content, second anchor gets aria-label only without duplicate aria-owns.
            const anchorsA = Array.from(paneA.querySelectorAll<HTMLAnchorElement>('.linkAnnotation a'));
            const anchorsB = Array.from(paneB.querySelectorAll<HTMLAnchorElement>('.linkAnnotation a'));
            expect(anchorsA).toHaveLength(2);
            expect(anchorsB).toHaveLength(2);
            expect(anchorsA[0]!.getAttribute('aria-owns')).toBeTruthy();
            expect(anchorsA[1]!.hasAttribute('aria-owns')).toBe(false);
            expect(anchorsA[1]!.getAttribute('aria-label')).toBe('Alpha Reference Link');
            expect(anchorsA[0]!.id).not.toBe(anchorsB[0]!.id);
            // Logical data attributes keep raw PDF refs unchanged.
            expect(anchorsA[0]!.dataset.elementId).toBe(anchorsB[0]!.dataset.elementId);

            // Keyboard activation works independently on both panes.
            anchorsA[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            anchorsB[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(2);
            vi.mocked(platformApi.shell.openExternal).mockClear();

            // Search / logical text parity preserved.
            const searchRangeA = createTextLayerRangeForSearchOccurrence(mountedA.shell.textLayerDiv, {
                text: 'Alpha Heading',
                pageMatchIndex: 0,
            });
            const searchRangeB = createTextLayerRangeForSearchOccurrence(mountedB.shell.textLayerDiv, {
                text: 'Alpha Heading',
                pageMatchIndex: 0,
            });
            expect(searchRangeA?.toString()).toBe('Alpha Heading');
            expect(searchRangeB?.toString()).toBe('Alpha Heading');
            expect(getCachedTextLayerIndex(mountedA.shell.textLayerDiv).text).toContain('Alpha Link Text');
            clearTextLayerTextMapping(mountedA.shell.textLayerDiv);
            clearTextLayerTextMapping(mountedB.shell.textLayerDiv);
        }

        // 2. Two DIFFERENT Rust-backed documents that reuse identical object IDs mounted side by side.
        {
            document.body.replaceChildren();
            const paneA = document.createElement('div');
            const paneB = document.createElement('div');
            document.body.append(paneA, paneB);

            const mountedA = await mountThroughRenderers(paneA, docABytes, 'text-first');
            const mountedB = await mountThroughRenderers(paneB, docBBytes, 'annotations-first');

            // Confirm the two distinct Rust documents actually reuse the exact same raw annotation ID.
            expect(mountedA.annotations[0]!.id).toBe(mountedB.annotations[0]!.id);

            const audit = auditScopedIdRefs([paneA, paneB]);
            expect(audit.duplicateIds).toEqual([]);
            expect(audit.crossPaneRefs).toEqual([]);
            expect(audit.danglingRefs).toEqual([]);
            expect(audit.resolvedOwnPaneRefs).toBeGreaterThanOrEqual(10);

            const anchorA = paneA.querySelector<HTMLAnchorElement>('.linkAnnotation a')!;
            const anchorB = paneB.querySelector<HTMLAnchorElement>('.linkAnnotation a')!;
            expect(anchorA.getAttribute('aria-label')).toBe('Alpha Reference Link');
            expect(anchorB.getAttribute('aria-label')).toBe('Beta Reference Link');
            anchorA.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            anchorB.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).toHaveBeenNthCalledWith(1, 'https://example.com/alpha');
            expect(platformApi.shell.openExternal).toHaveBeenNthCalledWith(2, 'https://example.com/beta');
        }

        // 3. Real tagged table + tagged figure fixtures in split panes.
        for (const bytes of [tableBytes, figureBytes]) {
            document.body.replaceChildren();
            const paneA = document.createElement('div');
            const paneB = document.createElement('div');
            document.body.append(paneA, paneB);

            await mountThroughRenderers(paneA, bytes, 'text-first');
            await mountThroughRenderers(paneB, bytes, 'annotations-first');

            const audit = auditScopedIdRefs([paneA, paneB]);
            expect(audit.duplicateIds).toEqual([]);
            expect(audit.crossPaneRefs).toEqual([]);
            expect(audit.danglingRefs).toEqual([]);
            expect(audit.resolvedOwnPaneRefs).toBeGreaterThan(0);
        }
    });

    it('reconciles ownership on widgets, OCG/hidden toggling, unmount, annotation destroy, aborted staging, and retained selection', async () => {
        const pane = document.createElement('div');
        document.body.append(pane);
        const { pageContainer, renderLayer, textLayerDiv, annotationLayerDiv } = createMountedPageShell(pane, 1);
        const viewport = createPdfPageViewport({ viewBox: [0, 0, 400, 300], scale: 1, rotation: 0 });

        const structTree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                {
                    role: 'P',
                    children: [
                        { type: 'content', id: 'p1_mc0' },
                        { type: 'content', id: 'p1_mc_absent' },
                    ],
                },
                {
                    role: 'Link',
                    alt: 'Multipart link',
                    children: [
                        { type: 'content', id: 'p1_mc1' },
                        { type: 'annotation', id: 'pdfjs_internal_id_link-a' },
                        { type: 'annotation', id: 'pdfjs_internal_id_link-b' },
                    ],
                },
                {
                    role: 'Form',
                    alt: 'Email input',
                    children: [{ type: 'annotation', id: 'pdfjs_internal_id_widget-1' }],
                },
            ],
        };
        const textContent: IPdfTextContent = {
            lang: 'en',
            styles: { f1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2 } },
            items: [
                { type: 'beginMarkedContentProps', id: 'p1_mc0' },
                {
                    str: 'Intro paragraph',
                    dir: 'ltr',
                    transform: [12, 0, 0, 12, 40, 240],
                    width: 90,
                    height: 12,
                    fontName: 'f1',
                    hasEOL: true,
                },
                { type: 'endMarkedContent' },
                { type: 'beginMarkedContentProps', id: 'p1_mc1' },
                { str: 'Click here', dir: 'ltr', transform: [12, 0, 0, 12, 40, 200], width: 70, height: 12, fontName: 'f1', hasEOL: false },
                { type: 'endMarkedContent' },
            ],
        };

        const createPage = () =>
            cast<IPdfPage>({
                pageNumber: 1,
                view: [0, 0, 400, 300],
                rotate: 0,
                getTextContent: vi.fn(async () => textContent),
                getStructTree: vi.fn(async () => structTree),
            });

        const textRenderer = usePdfTextLayerRenderer({
            searchPageMatches: new Map(),
            currentSearchMatch: null,
            workingCopyPath: null,
            documentRevisionToken: null,
        });
        const page1 = createPage();
        await textRenderer.renderTextLayer(page1, textLayerDiv, viewport, undefined, { eagerTextLayer: true });

        // Absent MCID (`p1_mc_absent`) must not produce a dangling aria-owns.
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);

        const linkService = createLinkService();
        const baseAnnotations: IRenderablePdfAnnotation[] = [
            { id: 'link-a', annotationType: 2, rect: [40, 195, 90, 215], dest: ['p2'] },
            { id: 'link-b', annotationType: 2, rect: [95, 195, 150, 215], dest: ['p2'] },
            { id: 'widget-1', annotationType: 20, fieldType: 'Tx', fieldName: 'email', rect: [40, 140, 180, 160] },
        ];

        // 1. Mount with renderForms: true -> widget and first multipart link rect are owned.
        await renderPdfAnnotationLayer({
            div: annotationLayerDiv,
            page: page1,
            viewport,
            linkService,
            annotations: baseAnnotations,
            renderForms: true,
        });
        textRenderer.syncStructTreeAnnotationLinks(textLayerDiv, annotationLayerDiv);
        await vi.waitFor(() => {
            expect(annotationLayerDiv.querySelector('a[data-element-id="link-a"]')?.getAttribute('aria-owns')).toBeTruthy();
        });
        const widgetInput = annotationLayerDiv.querySelector<HTMLInputElement>('input[data-element-id="widget-1"]')!;
        expect(renderLayer.querySelector(`.structTree [aria-owns="${widgetInput.id}"]`)).not.toBeNull();
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);

        // 2. OCG / hidden toggle: hide link-a -> ownership fails over cleanly to link-b with zero dangling refs.
        await renderPdfAnnotationLayer({
            div: annotationLayerDiv,
            page: page1,
            viewport,
            linkService,
            annotations: [{ ...baseAnnotations[0]!, hidden: true }, baseAnnotations[1]!, baseAnnotations[2]!],
            renderForms: false,
        });
        textRenderer.syncStructTreeAnnotationLinks(textLayerDiv, annotationLayerDiv);
        await vi.waitFor(() => {
            expect(annotationLayerDiv.querySelector('a[data-element-id="link-b"]')?.getAttribute('aria-owns')).toBeTruthy();
        });
        expect(annotationLayerDiv.querySelector('a[data-element-id="link-a"]')?.hasAttribute('aria-owns')).toBe(false);
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);

        // 3. Aborted atomic staging: clone page container off-DOM, render staged text+struct, abort and clean up -> live pane untouched!
        const liveScope = ensurePdfPageIdentityScope(pageContainer);
        const abortedHost = pageContainer.cloneNode(false) as HTMLElement;
        const abortedRenderLayer = document.createElement('div');
        abortedRenderLayer.className = 'page_canvas__render-layer';
        const abortedText = document.createElement('div');
        abortedText.className = pdfViewerDomClasses.textLayer;
        abortedHost.append(abortedRenderLayer, abortedText);
        await textRenderer.renderTextLayer(createPage(), abortedText, viewport, undefined, { eagerTextLayer: true });
        expect(ensurePdfPageIdentityScope(abortedText)).toBe(liveScope);
        textRenderer.cleanupTextLayerDom(abortedText);
        // Live anchor in mounted pane MUST still have its aria-owns intact!
        expect(annotationLayerDiv.querySelector('a[data-element-id="link-b"]')?.getAttribute('aria-owns')).toBeTruthy();
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);

        // 4. Retained active selection (`retainSelectedTextLayer`) on a tagged PDF:
        //    preserves live text DOM node, adopts staged structTree, and keeps valid ownership without duplicate .structTree!
        const originalTextNode = textLayerDiv.querySelector<HTMLElement>('.markedContent span')!;
        const stagedHost = pageContainer.cloneNode(false) as HTMLElement;
        const stagedRenderLayer = document.createElement('div');
        stagedRenderLayer.className = 'page_canvas__render-layer';
        const stagedText = document.createElement('div');
        stagedText.className = pdfViewerDomClasses.textLayer;
        stagedHost.append(stagedRenderLayer, stagedText);
        const page2Revision = createPage();
        await textRenderer.renderTextLayer(page2Revision, stagedText, viewport, undefined, { eagerTextLayer: true });
        const retained = textRenderer.retainSelectedTextLayer(textLayerDiv, stagedText);
        expect(retained).toBe(true);
        expect(textLayerDiv.contains(originalTextNode)).toBe(true);
        expect(pageContainer.querySelectorAll('.structTree')).toHaveLength(1);
        expect(stagedHost.querySelectorAll('.structTree')).toHaveLength(0);
        await vi.waitFor(() => {
            expect(annotationLayerDiv.querySelector('a[data-element-id="link-b"]')?.getAttribute('aria-owns')).toBeTruthy();
        });
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);

        // 5. Destroying annotation layer clears structTree annotation ownership synchronously (zero dangling refs).
        destroyPdfAnnotationLayer(annotationLayerDiv);
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);
        expect(renderLayer.querySelector('.structTree [role="link"]')).not.toBeNull();

        // 6. Re-mount annotation layer, then unmount/demote text layer -> live anchor's aria-owns is cleared synchronously!
        await renderPdfAnnotationLayer({
            div: annotationLayerDiv,
            page: page2Revision,
            viewport,
            linkService,
            annotations: [baseAnnotations[1]!],
            renderForms: false,
        });
        textRenderer.syncStructTreeAnnotationLinks(textLayerDiv, annotationLayerDiv);
        const liveAnchor = annotationLayerDiv.querySelector<HTMLAnchorElement>('a[data-element-id="link-b"]')!;
        await vi.waitFor(() => {
            expect(liveAnchor.getAttribute('aria-owns')).toBeTruthy();
        });
        textRenderer.cleanupTextLayerDom(textLayerDiv);
        expect(liveAnchor.hasAttribute('aria-owns')).toBe(false);
        expect(pageContainer.querySelector(pdfViewerDomSelectors.pageContainer)).toBeNull();
        expect(auditScopedIdRefs([pane]).danglingRefs).toEqual([]);
    });
});
