import pdfjsRuntime, {AnnotationLayer, TextLayer} from '@app/services/pdfjs/runtimeLib';
import type {AnnotationLayer as TAnnotationLayer} from 'pdfjs-dist/types/src/display/annotation_layer';
import type {IPdfjsLinkService} from '@app/types/pdfjsLinkService';
import {getPdfjsAssetDir} from '@app/services/pdfjs/viewerAssets';
import type {IPdfAnnotation, IPdfPage, IPdfTextContent, IPdfViewport} from '@app/types/pdfDocument';

export interface ICreatePdfjsAnnotationLayerOptions {
    div: HTMLDivElement;
    page: IPdfPage;
    viewport: IPdfViewport;
    annotationCanvasMap?: Map<string, HTMLCanvasElement> | null | undefined;
    linkService: IPdfjsLinkService;
}

export interface IRenderPdfjsAnnotationLayerOptions {
    annotations: readonly IPdfAnnotation[];
    div: HTMLDivElement;
    page: IPdfPage;
    viewport: IPdfViewport;
    linkService: IPdfjsLinkService;
    renderForms: boolean;
}

export interface ICreatePdfjsTextLayerOptions {
    textContentSource: IPdfTextContent | ReadableStream;
    container: HTMLElement;
    viewport: IPdfViewport;
}

export interface IPdfTextLayer {
    render(): Promise<unknown>;
    update(options: {viewport: IPdfViewport}): void;
    cancel(): void;
    readonly textDivs: HTMLElement[];
    readonly textContentItemsStr: string[];
}

export interface IPdfStructTreeLayer {
    render(): Promise<unknown>;
    updateTextLayer(): void;
    getAriaAttributes?(
        annotationId: string,
        options?: {
            enableLinkOwnership?: boolean;
        },
    ): Promise<Map<string, string> | null | undefined>;
}

type TAnnotationLayerCtorParams = ConstructorParameters<typeof AnnotationLayer>[0];
type TAnnotationLayerRenderParams = Parameters<TAnnotationLayer['render']>[0];

export function createPdfjsAnnotationLayer(options: ICreatePdfjsAnnotationLayerOptions) {
    return new AnnotationLayer({
        div: options.div,
        page: options.page,
        viewport: options.viewport,
        accessibilityManager: null,
        annotationCanvasMap: options.annotationCanvasMap ?? null,
        annotationEditorUIManager: null,
        structTreeLayer: null,
        commentManager: null,
        linkService: options.linkService as unknown as TAnnotationLayerCtorParams['linkService'],
        // The canonical EVB store owns annotation state; PDF.js storage stays unused.
        annotationStorage: undefined,
    });
}

export function renderPdfjsAnnotationLayer(layer: TAnnotationLayer, options: IRenderPdfjsAnnotationLayerOptions) {
    return layer.render({
        annotations: options.annotations as TAnnotationLayerRenderParams['annotations'],
        viewport: options.viewport,
        div: options.div,
        page: options.page as unknown as TAnnotationLayerRenderParams['page'],
        linkService: options.linkService as unknown as TAnnotationLayerRenderParams['linkService'],
        renderForms: options.renderForms,
        imageResourcesPath: getPdfjsAssetDir('images'),
    });
}

export function createPdfjsTextLayer(options: ICreatePdfjsTextLayerOptions): IPdfTextLayer {
    return new TextLayer(options as ConstructorParameters<typeof TextLayer>[0]);
}

export async function createPdfjsStructTreeLayer(options: {page: IPdfPage; rawDims: object}): Promise<IPdfStructTreeLayer> {
    (globalThis as typeof globalThis & {pdfjsLib?: typeof pdfjsRuntime}).pdfjsLib ??= pdfjsRuntime;
    const {StructTreeLayerBuilder} = await import('pdfjs-dist/legacy/web/pdf_viewer.mjs');
    return new StructTreeLayerBuilder(options.page, options.rawDims);
}
