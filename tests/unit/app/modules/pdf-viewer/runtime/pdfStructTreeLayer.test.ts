// @vitest-environment happy-dom
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { PDFDocument, PDFName, PDFNumber, PDFString } from 'pdf-lib';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    allocatePdfPageIdentityScope,
    ensurePdfPageIdentityScope,
    formatPdfAnnotationDomId,
    formatPdfMarkedContentDomId,
    pdfViewerDomClasses,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IPdfPage, IPdfTextContent } from '@app/types/pdfDocument';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import { createPdfTextLayer } from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';
import {
    createPdfStructTreeLayer,
    type IPdfStructTreeLayer,
    type IPdfStructTreeNode,
} from '@app/modules/pdf-viewer/runtime/rendering/createPdfStructTreeLayer';
import { cast } from '@tests/helpers/cast';

import { usePdfTextLayerRenderer } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer';

function createMockPage(tree: unknown, options: { pageNumber?: number; rejectWith?: Error; omitMethod?: boolean } = {}): IPdfPage {
    const pageNumber = options.pageNumber ?? 1;
    if (options.omitMethod) {
        return cast<IPdfPage>({ pageNumber });
    }
    const getStructTree = options.rejectWith
        ? vi.fn(async () => {
              throw options.rejectWith;
          })
        : vi.fn(async () => tree);
    return cast<IPdfPage>({
        pageNumber,
        getStructTree,
    });
}

function measureMaxDomDepth(root: Element): number {
    let maxDepth = 0;
    const stack: Array<{ element: Element; depth: number }> = [{ element: root, depth: 0 }];
    while (stack.length > 0) {
        const current = stack.pop()!;
        if (current.depth > maxDepth) {
            maxDepth = current.depth;
        }
        for (const child of current.element.children) {
            stack.push({ element: child, depth: current.depth + 1 });
        }
    }
    return maxDepth;
}

describe('createPdfStructTreeLayer', () => {
    afterEach(() => {
        document.body.replaceChildren();
        vi.restoreAllMocks();
    });

    it('maps PDF 1.7 and PDF 2.0 structure roles, headings, language, alt text, and omits artifacts', async () => {
        const tree: IPdfStructTreeNode = {
            role: 'Root',
            lang: 'en-US',
            children: [
                {
                    role: 'Document',
                    children: [
                        { role: 'Title', children: [{ type: 'content', id: 'mc_title' }] },
                        { role: 'H1', children: [{ type: 'content', id: 'mc_h1' }] },
                        { role: 'H2', children: [{ type: 'content', id: 'mc_h2' }] },
                        { role: 'H7', children: [{ type: 'content', id: 'mc_h7' }] },
                        { role: 'H', children: [{ type: 'content', id: 'mc_h' }] },
                        {
                            role: 'Sect',
                            alt: 'Introduction',
                            children: [
                                { role: 'P', lang: 'fr', children: [{ type: 'content', id: 'mc_p' }] },
                                { role: 'BlockQuote', children: [{ type: 'content', id: 'mc_bq' }] },
                                { role: 'Aside', children: [{ type: 'content', id: 'mc_aside' }] },
                                { role: 'Note', children: [{ type: 'content', id: 'mc_note' }] },
                                { role: 'FENote', children: [{ type: 'content', id: 'mc_fenote' }] },
                                { role: 'Code', children: [{ type: 'content', id: 'mc_code' }] },
                                { role: 'Em', children: [{ type: 'content', id: 'mc_em' }] },
                                { role: 'Strong', children: [{ type: 'content', id: 'mc_strong' }] },
                                { role: 'Sub', children: [{ type: 'content', id: 'mc_sub' }] },
                                { role: 'Formula', alt: 'E equals m c squared', children: [{ type: 'content', id: 'mc_math' }] },
                                { role: 'Form', alt: 'Contact form', children: [{ type: 'content', id: 'mc_form' }] },
                                { role: 'CustomVendorTag', children: [{ type: 'content', id: 'mc_custom' }] },
                                { role: 'Artifact', children: [{ type: 'content', id: 'mc_artifact' }] },
                            ],
                        },
                        {
                            role: 'Sect',
                            children: [{ role: 'P', actualText: 'Replacement text', children: [{ type: 'content', id: 'mc_actual' }] }],
                        },
                        {
                            role: 'L',
                            children: [
                                {
                                    role: 'LI',
                                    children: [
                                        { role: 'Lbl', children: [{ type: 'content', id: 'mc_lbl' }] },
                                        { role: 'LBody', children: [{ type: 'content', id: 'mc_lbody' }] },
                                    ],
                                },
                            ],
                        },
                        {
                            role: 'TOC',
                            children: [{ role: 'TOCI', children: [{ type: 'content', id: 'mc_toci' }] }],
                        },
                    ],
                },
            ],
        };

        const layer: IPdfStructTreeLayer = createPdfStructTreeLayer({
            page: createMockPage(tree),
            rawDims: { pageWidth: 612, pageHeight: 792, pageX: 0, pageY: 0 },
        });
        const dom = await layer.render();
        expect(dom).toBeInstanceOf(HTMLElement);
        expect(dom?.className).toBe('structTree');
        expect(dom?.getAttribute('lang')).toBe('en-US');

        const docEl = dom!.querySelector('[role="document"]');
        expect(docEl).not.toBeNull();

        const mc = (id: string) => formatPdfMarkedContentDomId(layer.identityScope, id);
        const headings = Array.from(dom!.querySelectorAll('[role="heading"]'));
        expect(headings.map((el) => [el.getAttribute('aria-level'), el.getAttribute('aria-owns')])).toEqual([
            ['1', mc('mc_title')],
            ['1', mc('mc_h1')],
            ['2', mc('mc_h2')],
            ['7', mc('mc_h7')],
            [null, mc('mc_h')],
        ]);

        expect(dom!.querySelector('[role="region"][aria-label="Introduction"]')).not.toBeNull();
        expect(dom!.querySelector('[role="group"] [role="paragraph"][aria-label="Replacement text"]')).not.toBeNull();
        expect(dom!.querySelector(`[role="paragraph"][lang="fr"][aria-owns="${mc('mc_p')}"]`)).not.toBeNull();
        expect(dom!.querySelector(`[role="blockquote"][aria-owns="${mc('mc_bq')}"]`)).not.toBeNull();
        expect(dom!.querySelector(`[role="complementary"][aria-owns="${mc('mc_aside')}"]`)).not.toBeNull();
        expect(dom!.querySelectorAll('[role="note"]')).toHaveLength(2);
        expect(dom!.querySelector(`[role="code"][aria-owns="${mc('mc_code')}"]`)).not.toBeNull();
        expect(dom!.querySelector(`[role="emphasis"][aria-owns="${mc('mc_em')}"]`)).not.toBeNull();
        expect(dom!.querySelector(`[role="strong"][aria-owns="${mc('mc_strong')}"]`)).not.toBeNull();
        expect(dom!.querySelector(`[role="subscript"][aria-owns="${mc('mc_sub')}"]`)).not.toBeNull();
        expect(dom!.querySelector('[role="math"][aria-label="E equals m c squared"]')).not.toBeNull();
        expect(dom!.querySelector('[role="form"][aria-label="Contact form"]')).not.toBeNull();
        // Unknown custom roles still preserve their tagged content without invalid ARIA roles.
        expect(dom!.querySelector(`[aria-owns="${mc('mc_custom')}"]`)?.hasAttribute('role')).toBe(false);
        // Artifacts are omitted from the accessible structure tree.
        expect(dom!.querySelector(`[aria-owns="${mc('mc_artifact')}"]`)).toBeNull();
        // Lists and TOCs map to list / listitem.
        expect(dom!.querySelectorAll('[role="list"]')).toHaveLength(2);
        expect(dom!.querySelectorAll('[role="listitem"]')).toHaveLength(2);
    });

    it('maps table scopes, spans, summary, short descriptions, and resolves header structIds safely', async () => {
        const tree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                {
                    role: 'Table',
                    summary: 'Quarterly financial breakdown',
                    children: [
                        { role: 'Caption', children: [{ type: 'content', id: 'mc_cap' }] },
                        {
                            role: 'THead',
                            children: [
                                {
                                    role: 'TR',
                                    children: [
                                        {
                                            role: 'TH',
                                            scope: 'Column',
                                            structId: 'hdr col 1',
                                            colSpan: 2,
                                            short: 'Q1-Q2',
                                            children: [{ type: 'content', id: 'mc_th_col' }],
                                        },
                                    ],
                                },
                            ],
                        },
                        {
                            role: 'TBody',
                            children: [
                                {
                                    role: 'TR',
                                    children: [
                                        {
                                            role: 'TH',
                                            scope: 'Row',
                                            structId: 'hdr_row_1',
                                            rowSpan: 2,
                                            children: [{ type: 'content', id: 'mc_th_row' }],
                                        },
                                        {
                                            role: 'TD',
                                            rowSpan: 1,
                                            colSpan: 3,
                                            headers: ['hdr col 1', 'hdr_row_1', 'hdr_row_1', 'missing_hdr'],
                                            children: [{ type: 'content', id: 'mc_td_1' }],
                                        },
                                    ],
                                },
                            ],
                        },
                    ],
                },
            ],
        };

        const layer = createPdfStructTreeLayer({ page: createMockPage(tree) });
        const dom = await layer.render();
        expect(dom).not.toBeNull();

        const table = dom!.querySelector('[role="table"]');
        expect(table?.getAttribute('aria-description')).toBe('Quarterly financial breakdown');
        expect(
            table?.querySelector(`[role="caption"][aria-owns="${formatPdfMarkedContentDomId(layer.identityScope, 'mc_cap')}"]`),
        ).not.toBeNull();
        expect(table?.querySelectorAll('[role="rowgroup"]')).toHaveLength(2);

        const colHeader = table!.querySelector<HTMLElement>('[role="columnheader"]')!;
        const rowHeader = table!.querySelector<HTMLElement>('[role="rowheader"]')!;
        const cell = table!.querySelector<HTMLElement>('[role="cell"]')!;

        expect(colHeader.getAttribute('aria-colspan')).toBe('2');
        expect(colHeader.getAttribute('aria-description')).toBe('Q1-Q2');
        expect(colHeader.id).toBeTruthy();
        expect(colHeader.id).not.toMatch(/\s/u);

        expect(rowHeader.getAttribute('aria-rowspan')).toBe('2');
        expect(rowHeader.id).toBeTruthy();

        // rowSpan=1 is omitted; colSpan=3 is emitted; headers resolve to unique safe DOM IDs.
        expect(cell.hasAttribute('aria-rowspan')).toBe(false);
        expect(cell.getAttribute('aria-colspan')).toBe('3');
        expect(cell.getAttribute('aria-describedby')).toBe(`${colHeader.id} ${rowHeader.id}`);
    });

    it('preserves exact tagged reading order for interleaved content and deduplicates repeated MCIDs', async () => {
        const tree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                {
                    role: 'P',
                    children: [
                        { type: 'content', id: 'mc_second_visually' },
                        { role: 'Strong', children: [{ type: 'content', id: 'mc_emphasis' }] },
                        { type: 'content', id: 'mc_first_visually' },
                        // Malformed duplicate MCID must not be claimed twice.
                        { type: 'content', id: 'mc_second_visually' },
                    ],
                },
            ],
        };

        const layer = createPdfStructTreeLayer({ page: createMockPage(tree) });
        const dom = await layer.render();
        const mc = (id: string) => formatPdfMarkedContentDomId(layer.identityScope, id);
        const paragraph = dom!.querySelector('[role="paragraph"]')!;
        const childOwned = Array.from(paragraph.children).map((el) => [el.getAttribute('role'), el.getAttribute('aria-owns')]);
        expect(childOwned).toEqual([
            [null, mc('mc_second_visually')],
            ['strong', mc('mc_emphasis')],
            [null, mc('mc_first_visually')],
        ]);
    });

    it('positions figure bbox overlays in the text layer using rawDims and stays idempotent', async () => {
        const identityScope = allocatePdfPageIdentityScope();
        const textLayerDiv = document.createElement('div');
        textLayerDiv.className = pdfViewerDomClasses.textLayer;
        const mcSpan = document.createElement('span');
        mcSpan.className = 'markedContent';
        mcSpan.id = formatPdfMarkedContentDomId(identityScope, 'p1_fig_0');
        textLayerDiv.append(mcSpan);
        const otherView = textLayerDiv.cloneNode(true);
        document.body.append(otherView);

        const tree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                {
                    role: 'Figure',
                    alt: 'System architecture diagram',
                    lang: 'en',
                    // CropBox origin (50, 100), size (600, 800): top-left quarter box [50, 700, 350, 900].
                    bbox: [50, 700, 350, 900],
                    children: [{ type: 'content', id: 'p1_fig_0' }],
                },
                {
                    // Alt-only Figure with no content leaves still renders in the struct tree.
                    role: 'Figure',
                    alt: 'Decorative seal',
                    children: [],
                },
            ],
        };

        const layer = createPdfStructTreeLayer({
            page: createMockPage(tree),
            rawDims: { pageX: 50, pageY: 100, pageWidth: 600, pageHeight: 800 },
            identityScope,
        });
        const dom = await layer.render();
        expect(dom?.querySelectorAll('[role="figure"]')).toHaveLength(2);
        expect(dom?.querySelector('[role="figure"][aria-label="Decorative seal"]')).not.toBeNull();

        layer.updateTextLayer(textLayerDiv);
        layer.updateTextLayer(textLayerDiv);

        expect(otherView.textContent).toBe('');
        expect(otherView.isEqualNode(textLayerDiv)).toBe(false);
        const overlays = mcSpan.querySelectorAll<HTMLElement>('span[role="img"]');
        expect(overlays).toHaveLength(1);
        const overlay = overlays[0]!;
        expect(overlay.getAttribute('aria-label')).toBe('System architecture diagram');
        expect(overlay.getAttribute('lang')).toBe('en');
        expect(overlay.style.left).toBe('0%');
        expect(overlay.style.top).toBe('0%');
        expect(overlay.style.width).toBe('50%');
        expect(overlay.style.height).toBe('25%');
    });

    it('transfers Link ARIA ownership onto eligible native anchors idempotently and handles disabled/restored ownership', async () => {
        const tree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                {
                    role: 'P',
                    children: [
                        {
                            role: 'Link',
                            alt: 'Tagged chapter seven',
                            lang: 'en',
                            children: [
                                { type: 'content', id: 'p1_link_mc0' },
                                { type: 'annotation', id: 'pdfjs_internal_id_tagged-1' },
                            ],
                        },
                        {
                            role: 'Link',
                            alt: 'Multi-rect link',
                            children: [
                                { type: 'content', id: 'p1_link_mc1' },
                                { type: 'annotation', id: 'pdfjs_internal_id_multi-a' },
                                { type: 'annotation', id: 'pdfjs_internal_id_multi-b' },
                            ],
                        },
                        {
                            role: 'Link',
                            alt: 'Nested annot wrapper link',
                            children: [
                                { type: 'content', id: 'p1_link_mc2' },
                                { role: 'Annot', children: [{ type: 'annotation', id: 'wrapped-1' }] },
                            ],
                        },
                        {
                            role: 'Form',
                            alt: 'Signature field',
                            children: [{ type: 'annotation', id: 'pdfjs_internal_id_form-1' }],
                        },
                    ],
                },
            ],
        };

        const layer = createPdfStructTreeLayer({ page: createMockPage(tree) });
        const dom = await layer.render();
        expect(dom).not.toBeNull();

        const links = Array.from(dom!.querySelectorAll<HTMLElement>('[role="link"]'));
        expect(links).toHaveLength(3);
        const [firstLink, multiLink, wrappedLink] = links;

        // 1. Ineligible (hidden/OCG-gated) link keeps role="link" and does not transfer aria-owns.
        const disabledAttrs = await layer.getAriaAttributes?.('pdfjs_internal_id_tagged-1', { enableLinkOwnership: false });
        expect(disabledAttrs?.get('aria-label')).toBe('Tagged chapter seven');
        expect(disabledAttrs?.has('aria-owns')).toBe(false);
        expect(firstLink!.getAttribute('role')).toBe('link');

        // 2. Eligible link transfers ownership: removes role="link" and duplicate aria-label from wrapper.
        const enabledAttrs = await layer.getAriaAttributes?.('pdfjs_internal_id_tagged-1', { enableLinkOwnership: true });
        expect(enabledAttrs?.get('aria-label')).toBe('Tagged chapter seven');
        expect(enabledAttrs?.get('lang')).toBe('en');
        const ownedId = enabledAttrs?.get('aria-owns');
        expect(ownedId).toBeTruthy();
        expect(firstLink!.hasAttribute('role')).toBe(false);
        expect(firstLink!.hasAttribute('aria-label')).toBe(false);
        // Owned child is the content leaf, never the annotation leaf itself (no cycle).
        const ownedEl = dom!.querySelector(`#${ownedId}`);
        expect(ownedEl?.getAttribute('aria-owns')).toBe(formatPdfMarkedContentDomId(layer.identityScope, 'p1_link_mc0'));

        // 3. Repeated calls (e.g. annotation layer re-render) are idempotent.
        const repeatedAttrs = await layer.getAriaAttributes?.('pdfjs_internal_id_tagged-1', { enableLinkOwnership: true });
        expect(repeatedAttrs?.get('aria-label')).toBe('Tagged chapter seven');
        expect(repeatedAttrs?.get('aria-owns')).toBe(ownedId);

        // 4. Flipping back to ineligible restores role="link" and aria-label on the struct wrapper.
        await layer.getAriaAttributes?.('pdfjs_internal_id_tagged-1', { enableLinkOwnership: false });
        expect(firstLink!.getAttribute('role')).toBe('link');
        expect(firstLink!.getAttribute('aria-label')).toBe('Tagged chapter seven');

        // 5. Multi-annotation Link only grants aria-owns to the first claiming annotation.
        const multiA = await layer.getAriaAttributes?.('pdfjs_internal_id_multi-a', { enableLinkOwnership: true });
        const multiB = await layer.getAriaAttributes?.('pdfjs_internal_id_multi-b', { enableLinkOwnership: true });
        expect(multiA?.get('aria-owns')).toBeTruthy();
        expect(multiB?.get('aria-label')).toBe('Multi-rect link');
        expect(multiB?.has('aria-owns')).toBe(false);
        expect(multiLink!.hasAttribute('role')).toBe(false);

        // 6. Nested Annot wrapper inside Link works with prefixed/unprefixed annotation ID lookup.
        const wrappedAttrs = await layer.getAriaAttributes?.('pdfjs_internal_id_wrapped-1', { enableLinkOwnership: true });
        expect(wrappedAttrs?.get('aria-label')).toBe('Nested annot wrapper link');
        expect(wrappedAttrs?.get('aria-owns')).toBeTruthy();
        expect(wrappedLink!.hasAttribute('role')).toBe(false);

        // 7. Non-Link annotation preserves its container role while returning aria-label.
        const formEl = dom!.querySelector('[role="form"]');
        const formAttrs = await layer.getAriaAttributes?.('pdfjs_internal_id_form-1', { enableLinkOwnership: true });
        expect(formAttrs?.get('aria-label')).toBe('Signature field');
        expect(formAttrs?.has('aria-owns')).toBe(false);
        expect(formEl?.getAttribute('role')).toBe('form');
    });

    it('restores role="link" for alt-only Link when ownership flips back to false', async () => {
        const tree: IPdfStructTreeNode = {
            role: 'Root',
            children: [
                {
                    role: 'Link',
                    alt: 'Icon only link',
                    children: [{ type: 'annotation', id: 'pdfjs_internal_id_icon-1' }],
                },
            ],
        };
        const layer = createPdfStructTreeLayer({ page: createMockPage(tree) });
        const dom = await layer.render();
        const linkWrapper = dom!.querySelector<HTMLElement>('[role="link"]')!;

        const enabled = await layer.getAriaAttributes?.('pdfjs_internal_id_icon-1', { enableLinkOwnership: true });
        expect(enabled?.get('aria-label')).toBe('Icon only link');
        expect(enabled?.has('aria-owns')).toBe(false);
        expect(linkWrapper.hasAttribute('role')).toBe(false);

        await layer.getAriaAttributes?.('pdfjs_internal_id_icon-1', { enableLinkOwnership: false });
        expect(linkWrapper.getAttribute('role')).toBe('link');
        expect(linkWrapper.getAttribute('aria-label')).toBe('Icon only link');
    });

    it('integrates cleanly with usePdfTextLayerRenderer marked-content naming and annotation link sync', async () => {
        const pageContainer = document.createElement('div');
        pageContainer.className = pdfViewerDomClasses.pageContainer;
        pageContainer.dataset.page = '1';
        const renderLayer = document.createElement('div');
        renderLayer.className = 'page_canvas__render-layer';
        const textLayerDiv = document.createElement('div');
        textLayerDiv.className = pdfViewerDomClasses.textLayer;
        const annotationLayerDiv = document.createElement('div');
        annotationLayerDiv.className = pdfViewerDomClasses.annotationLayer;
        const linkSection = document.createElement('section');
        linkSection.className = 'linkAnnotation';
        const anchor = document.createElement('a');
        anchor.dataset.elementId = 'link-7';
        const pageScope = ensurePdfPageIdentityScope(pageContainer);
        anchor.id = formatPdfAnnotationDomId(pageScope, 'link-7');
        anchor.setAttribute('aria-label', 'Link to another place in this document');
        linkSection.append(anchor);
        annotationLayerDiv.append(linkSection);
        pageContainer.append(renderLayer, textLayerDiv, annotationLayerDiv);
        document.body.append(pageContainer);

        const viewport = createPdfPageViewport({ viewBox: [0, 0, 400, 300], scale: 1, rotation: 0 });
        const pdfPage = cast<IPdfPage>({
            pageNumber: 1,
            getTextContent: vi.fn(async () => ({
                lang: 'en',
                styles: { f1: { fontFamily: 'sans-serif', ascent: 0.8, descent: -0.2 } },
                items: [
                    { type: 'beginMarkedContentProps', id: 'p1_mc0' },
                    {
                        str: 'Chapter Seven',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 40, 240],
                        width: 90,
                        height: 12,
                        fontName: 'f1',
                        hasEOL: true,
                    },
                    { type: 'endMarkedContent' },
                    { type: 'beginMarkedContentProps', id: 'p1_mc1' },
                    {
                        str: 'Read details',
                        dir: 'ltr',
                        transform: [12, 0, 0, 12, 40, 210],
                        width: 80,
                        height: 12,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                    { type: 'endMarkedContent' },
                ],
            })),
            getStructTree: vi.fn(async () => ({
                role: 'Root',
                children: [
                    { role: 'H1', children: [{ type: 'content', id: 'p1_mc0' }] },
                    {
                        role: 'Link',
                        alt: 'Chapter Seven Details',
                        children: [
                            { type: 'content', id: 'p1_mc1' },
                            { type: 'annotation', id: 'pdfjs_internal_id_link-7' },
                        ],
                    },
                ],
            })),
        });

        const renderer = usePdfTextLayerRenderer({
            searchPageMatches: new Map(),
            currentSearchMatch: null,
            workingCopyPath: null,
            documentRevisionToken: null,
        });
        await renderer.renderTextLayer(pdfPage, textLayerDiv, viewport, undefined, { eagerTextLayer: true });

        const structTree = renderLayer.querySelector<HTMLElement>('.structTree');
        expect(structTree).not.toBeNull();
        // exposeMarkedContentNames populates aria-label directly on the heading owning p1_mc0.
        const heading = structTree!.querySelector('[role="heading"][aria-level="1"]');
        expect(heading?.getAttribute('aria-label')).toBe('Chapter Seven');

        // syncStructTreeAnnotationLinks transfers Link ARIA label and ownership onto the native anchor.
        await vi.waitFor(() => {
            expect(anchor.getAttribute('aria-label')).toBe('Chapter Seven Details');
        });
        const ownedId = anchor.getAttribute('aria-owns');
        expect(ownedId).toBeTruthy();
        expect(structTree!.querySelector(`#${ownedId}`)?.getAttribute('aria-label')).toBe('Read details');
        expect(structTree!.querySelector('[role="link"]')).toBeNull();
    });

    it('generates globally unique DOM IDs across concurrent instances (split panes) and awaits render lazily', async () => {
        const makeTree = (): IPdfStructTreeNode => ({
            role: 'Root',
            children: [
                {
                    role: 'Link',
                    alt: 'Jump',
                    children: [
                        { type: 'content', id: 'mc_shared' },
                        { type: 'annotation', id: 'pdfjs_internal_id_1R' },
                    ],
                },
            ],
        });

        const layerA = createPdfStructTreeLayer({ page: createMockPage(makeTree()) });
        const layerB = createPdfStructTreeLayer({ page: createMockPage(makeTree()) });

        // Calling getAriaAttributes before render() lazily triggers and awaits render().
        const [attrsA, attrsB] = await Promise.all([
            layerA.getAriaAttributes?.('pdfjs_internal_id_1R', { enableLinkOwnership: true }),
            layerB.getAriaAttributes?.('pdfjs_internal_id_1R', { enableLinkOwnership: true }),
        ]);

        expect(attrsA?.get('aria-owns')).toBeTruthy();
        expect(attrsB?.get('aria-owns')).toBeTruthy();
        expect(attrsA?.get('aria-owns')).not.toBe(attrsB?.get('aria-owns'));
    });

    it('bounds deep nesting, breaks object cycles, and handles malformed or empty structures safely', async () => {
        // 1. Deep 500-level nesting with a shallow valid branch does not overflow stack and caps DOM depth.
        let deepLeaf: IPdfStructTreeNode = { role: 'P', children: [{ type: 'content', id: 'mc_too_deep' }] };
        for (let i = 0; i < 500; i += 1) {
            deepLeaf = { role: 'Div', children: [deepLeaf] };
        }
        const deepTree: IPdfStructTreeNode = {
            role: 'Root',
            children: [{ role: 'P', children: [{ type: 'content', id: 'mc_shallow' }] }, deepLeaf],
        };
        const deepLayer = createPdfStructTreeLayer({ page: createMockPage(deepTree) });
        const deepDom = await deepLayer.render();
        expect(deepDom).not.toBeNull();
        expect(
            deepDom!.querySelector(`[aria-owns="${formatPdfMarkedContentDomId(deepLayer.identityScope, 'mc_shallow')}"]`),
        ).not.toBeNull();
        expect(measureMaxDomDepth(deepDom!)).toBeLessThanOrEqual(128);

        // 2. Direct object cycle terminates cleanly while preserving valid siblings.
        const cycleA: { role: string; children: unknown[] } = { role: 'Div', children: [] };
        const cycleB: { role: string; children: unknown[] } = { role: 'Div', children: [cycleA] };
        cycleA.children.push(cycleB);
        const cyclicTree = {
            role: 'Root',
            children: [cycleA, { role: 'P', children: [{ type: 'content', id: 'mc_after_cycle' }] }],
        };
        const cyclicLayer = createPdfStructTreeLayer({ page: createMockPage(cyclicTree) });
        const cyclicDom = await cyclicLayer.render();
        expect(
            cyclicDom?.querySelector(`[aria-owns="${formatPdfMarkedContentDomId(cyclicLayer.identityScope, 'mc_after_cycle')}"]`),
        ).not.toBeNull();

        // 3. Invalid / empty / missing / rejecting structures return null safely.
        expect(await createPdfStructTreeLayer({ page: createMockPage(null, { omitMethod: true }) }).render()).toBeNull();
        expect(await createPdfStructTreeLayer({ page: createMockPage(null) }).render()).toBeNull();
        expect(await createPdfStructTreeLayer({ page: createMockPage('bad') }).render()).toBeNull();
        expect(await createPdfStructTreeLayer({ page: createMockPage([]) }).render()).toBeNull();
        expect(await createPdfStructTreeLayer({ page: createMockPage({ role: 'Root', children: [null, 42, {}] }) }).render()).toBeNull();
        expect(
            await createPdfStructTreeLayer({
                page: createMockPage({
                    role: 'Root',
                    children: [{ role: 'P', children: [{ type: 'content', id: 'invalid id with spaces' }] }],
                }),
            }).render(),
        ).toBeNull();

        // 4. Rejecting getStructTree propagates from render(), while getAriaAttributes returns null safely.
        const failingLayer = createPdfStructTreeLayer({
            page: createMockPage(null, { rejectWith: new Error('corrupt structure tree') }),
        });
        await expect(failingLayer.render()).rejects.toThrow('corrupt structure tree');
        expect(await failingLayer.getAriaAttributes?.('pdfjs_internal_id_1R', { enableLinkOwnership: true })).toBeNull();

        // 5. Non-Root top-level node is wrapped in .structTree cleanly.
        const unwrappedLayer = createPdfStructTreeLayer({
            page: createMockPage({ role: 'P', children: [{ type: 'content', id: 'mc_direct' }] }),
        });
        const unwrappedDom = await unwrappedLayer.render();
        expect(unwrappedDom?.className).toBe('structTree');
        expect(
            unwrappedDom?.querySelector(
                `[role="paragraph"][aria-owns="${formatPdfMarkedContentDomId(unwrappedLayer.identityScope, 'mc_direct')}"]`,
            ),
        ).not.toBeNull();
    });

    it('renders real tagged PDF fixtures paired with the standalone text layer and tagged Link OBJR PDFs', async () => {
        const pdfjsLib = await import('pdfjs-dist/legacy/build/pdf.mjs');

        // Fixture 1: tagged-prose-table.pdf (real tagged Table -> TR -> TD with MCIDs)
        {
            const bytes = new Uint8Array(await readFile(resolve('tests/fixtures/pdf-text/tagged-prose-table.pdf')));
            const loadingTask = pdfjsLib.getDocument({ data: bytes, useSystemFonts: true, disableFontFace: true, verbosity: 0 });
            try {
                const doc = await loadingTask.promise;
                const page = await doc.getPage(1);
                const viewport = createPdfPageViewport({ viewBox: page.view, scale: 1, rotation: 0 });
                const textContent = (await page.getTextContent({ includeMarkedContent: true })) as unknown as IPdfTextContent;

                const textLayerDiv = document.createElement('div');
                textLayerDiv.className = pdfViewerDomClasses.textLayer;
                document.body.append(textLayerDiv);
                const identityScope = ensurePdfPageIdentityScope(textLayerDiv);
                await createPdfTextLayer({ textContentSource: textContent, container: textLayerDiv, viewport, identityScope }).render();

                const structLayer = createPdfStructTreeLayer({
                    page: cast<IPdfPage>(page),
                    rawDims: viewport.rawDims,
                    identityScope,
                });
                const dom = await structLayer.render();
                expect(dom).not.toBeNull();
                structLayer.updateTextLayer(textLayerDiv);

                const table = dom!.querySelector('[role="table"]');
                expect(table).not.toBeNull();
                const rows = table!.querySelectorAll('[role="row"]');
                const cells = table!.querySelectorAll('[role="cell"]');
                expect(rows.length).toBeGreaterThanOrEqual(4);
                expect(cells.length).toBe(rows.length * 2);

                const firstCellMcid = cells[0]!.getAttribute('aria-owns');
                expect(firstCellMcid).toBeTruthy();
                expect(textLayerDiv.querySelector(`#${firstCellMcid}`)?.textContent).toContain('Approval condition includes prior consent');
            } finally {
                await loadingTask.destroy();
            }
        }

        // Fixture 2: tagged.pdf (P with Alt="ORIGINAL-1") & layers-and-tags.pdf (Figure with Alt="A scanned diagram")
        {
            const taggedBytes = new Uint8Array(await readFile(resolve('tests/fixtures/electron/pdf-preservation/tagged.pdf')));
            const taggedTask = pdfjsLib.getDocument({ data: taggedBytes, useSystemFonts: true, disableFontFace: true, verbosity: 0 });
            try {
                const doc = await taggedTask.promise;
                const page = await doc.getPage(1);
                const dom = await createPdfStructTreeLayer({ page: cast<IPdfPage>(page) }).render();
                const paragraph = dom?.querySelector('[role="paragraph"]');
                expect(paragraph?.getAttribute('aria-label')).toBe('ORIGINAL-1');
                expect(paragraph?.getAttribute('aria-owns')).toBeTruthy();
            } finally {
                await taggedTask.destroy();
            }

            const figureBytes = new Uint8Array(await readFile(resolve('tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf')));
            const figureTask = pdfjsLib.getDocument({ data: figureBytes, useSystemFonts: true, disableFontFace: true, verbosity: 0 });
            try {
                const doc = await figureTask.promise;
                const page = await doc.getPage(1);
                const dom = await createPdfStructTreeLayer({ page: cast<IPdfPage>(page) }).render();
                const figure = dom?.querySelector('[role="figure"]');
                expect(figure?.getAttribute('aria-label')).toBe('A scanned diagram');
                expect(figure?.getAttribute('aria-owns')).toBeTruthy();
            } finally {
                await figureTask.destroy();
            }
        }

        // Fixture 3: Real PDF with tagged Link OBJR annotation parsed via getStructTree()
        {
            const pdf = await PDFDocument.create();
            const page = pdf.addPage([400, 300]);
            page.drawText('Visit Example', { x: 50, y: 200, size: 12 });
            const ctx = pdf.context;
            const linkAnnotRef = ctx.register(
                ctx.obj({
                    Type: 'Annot',
                    Subtype: 'Link',
                    Rect: [50, 195, 140, 215],
                    A: { S: 'URI', URI: PDFString.of('https://example.com') },
                    StructParent: 1,
                }),
            );
            page.node.set(PDFName.of('Annots'), ctx.obj([linkAnnotRef]));
            page.node.set(PDFName.of('StructParents'), PDFNumber.of(0));

            const objr = ctx.obj({ Type: 'OBJR', Pg: page.ref, Obj: linkAnnotRef });
            const linkElem = ctx.obj({
                Type: 'StructElem',
                S: 'Link',
                Alt: PDFString.of('Open Example Homepage'),
                Pg: page.ref,
                K: [objr],
            });
            const linkElemRef = ctx.register(linkElem);
            const docElem = ctx.obj({ Type: 'StructElem', S: 'Document', K: [linkElemRef] });
            const docElemRef = ctx.register(docElem);
            linkElem.set(PDFName.of('P'), docElemRef);
            const parentTreeRef = ctx.register(ctx.obj({ Nums: [0, [], 1, linkElemRef] }));
            const rootRef = ctx.register(ctx.obj({ Type: 'StructTreeRoot', K: [docElemRef], ParentTree: parentTreeRef }));
            docElem.set(PDFName.of('P'), rootRef);
            pdf.catalog.set(PDFName.of('StructTreeRoot'), rootRef);
            pdf.catalog.set(PDFName.of('MarkInfo'), ctx.obj({ Marked: true }));

            const bytes = await pdf.save();
            const linkTask = pdfjsLib.getDocument({ data: bytes, useSystemFonts: true, disableFontFace: true, verbosity: 0 });
            try {
                const doc = await linkTask.promise;
                const p1 = await doc.getPage(1);
                const annotations = await p1.getAnnotations();
                const linkId = annotations[0]!.id;

                const structLayer = createPdfStructTreeLayer({ page: cast<IPdfPage>(p1) });
                const dom = await structLayer.render();
                const linkWrapper = dom?.querySelector('[role="link"]');
                expect(linkWrapper?.getAttribute('aria-label')).toBe('Open Example Homepage');

                const attrs = await structLayer.getAriaAttributes?.(`pdfjs_internal_id_${linkId}`, { enableLinkOwnership: true });
                expect(attrs?.get('aria-label')).toBe('Open Example Homepage');
                expect(linkWrapper?.hasAttribute('role')).toBe(false);
                expect(linkWrapper?.hasAttribute('aria-label')).toBe(false);
            } finally {
                await linkTask.destroy();
            }
        }
    });
});
