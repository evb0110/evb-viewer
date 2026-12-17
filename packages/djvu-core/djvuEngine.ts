import * as v from 'valibot';
import { DJVU_COMPACT_FOREGROUND_SUBSAMPLE, DJVU_COMPACT_REAL_MASK_MIN_BYTES } from '@contracts/djvuConversionPolicy';
import { DJVU_SEARCH_MAX_PAGE_ZONES } from '@contracts/djvuResourceLimits';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import type {
    IDjvuComponentDirectory,
    IDjvuDocInfo,
    IDjvuOutlineRawItem,
    IDjvuPageInfo,
    IDjvuPageLayerSummary,
    IDjvuPageStructure,
    IDjvuPageTextRaw,
    IDjvuRenderedPage,
    IDjvuRenderPageOptions,
    IDjvuScopedRenderedPage,
} from '@djvu-core/djvuTypes';

export type { IDjvuPageLayerSummary };
import { DJVU_OUTLINE_MAX_BYTES } from '@djvu-core/djvuOutline';
import { DJVU_MAX_COMPONENT_BYTES, DJVU_MAX_LEGACY_BUNDLED_BYTES } from '@djvu-core/djvuSourceLayout';
import { analyzeForegroundColorRaster, encodePbmP4, encodePpmP6 } from '@djvu-core/djvuPnm';

import { callNativeWasmToolWithWriter, instantiateNativeWasmTool, type INativeWasmTool } from '@wasm-runtime/nativeWasmTool';

const encoder = new TextEncoder();
const MAX_COMPONENT_FETCH_RETRIES = 64;
const DIRM_TYPE_FLAGS: Record<IDjvuDocInfo['files'][number]['type'], number> = {
    include: 0,
    page: 1,
    thumbnail: 2,
    'shared-anno': 3,
};

const utf8Decoder = new TextDecoder();

const DJVU_ROTATION_SCHEMA = v.picklist([0, 90, 180, 270] as const);

const DJVU_DOC_INFO_SCHEMA: v.GenericSchema<unknown, IDjvuDocInfo> = v.object({
    pageCount: v.number(),
    docType: v.picklist(['single', 'bundled', 'indirect', 'old-bundled', 'old-indexed', 'unknown'] as const),
    hasOutline: v.boolean(),
    files: v.array(
        v.object({
            id: v.string(),
            name: v.string(),
            title: v.string(),
            type: v.picklist(['page', 'include', 'thumbnail', 'shared-anno'] as const),
            pageNumber: v.nullable(v.number()),
            size: v.number(),
        }),
    ),
});

const DJVU_PAGE_INFO_SCHEMA: v.GenericSchema<unknown, IDjvuPageInfo> = v.object({
    width: v.number(),
    height: v.number(),
    rawWidth: v.number(),
    rawHeight: v.number(),
    dpi: v.number(),
    rotation: DJVU_ROTATION_SCHEMA,
    pageType: v.picklist(['bitonal', 'photo', 'compound', 'unknown'] as const),
});

const DJVU_PAGE_LAYER_CHUNK_SCHEMA = v.object({
    present: v.boolean(),
    kind: v.string(),
    bytes: v.number(),
    width: v.nullable(v.number()),
    height: v.nullable(v.number()),
});

const DJVU_PAGE_STRUCTURE_SCHEMA: v.GenericSchema<unknown, IDjvuPageStructure> = v.object({
    pageNumber: v.number(),
    pageBytes: v.number(),
    rotation: DJVU_ROTATION_SCHEMA,
    info: v.nullable(
        v.object({
            width: v.number(),
            height: v.number(),
            dpi: v.number(),
        }),
    ),
    hasMask: v.boolean(),
    maskBytes: v.nullable(v.number()),
    background: v.nullable(DJVU_PAGE_LAYER_CHUNK_SCHEMA),
    foreground: v.nullable(DJVU_PAGE_LAYER_CHUNK_SCHEMA),
});

const DJVU_OUTLINE_ITEM_SCHEMA: v.GenericSchema<unknown, IDjvuOutlineRawItem> = v.object({
    title: v.string(),
    url: v.string(),
    children: v.lazy(() => v.array(DJVU_OUTLINE_ITEM_SCHEMA)),
});

const DJVU_OUTLINE_SCHEMA = v.array(DJVU_OUTLINE_ITEM_SCHEMA);

export function decodeDjvuOutline(output: Uint8Array) {
    if (output.length > DJVU_OUTLINE_MAX_BYTES) {
        throw new Error(`DjVu outline metadata exceeded ${DJVU_OUTLINE_MAX_BYTES} bytes`);
    }
    return v.parse(DJVU_OUTLINE_SCHEMA, JSON.parse(utf8Decoder.decode(output)));
}

const DJVU_PAGE_TEXT_RAW_SCHEMA: v.GenericSchema<unknown, IDjvuPageTextRaw> = v.object({
    text: v.string(),
    pageWidth: v.number(),
    pageHeight: v.number(),
    zones: v.array(
        v.object({
            type: v.string(),
            lineId: v.number(),
            xmin: v.number(),
            ymin: v.number(),
            xmax: v.number(),
            ymax: v.number(),
            text: v.string(),
        }),
    ),
});

const DJVU_METADATA_SCHEMA = v.record(v.string(), v.string());

export interface IDjvuEngineSource {
    loadEngine: () => Promise<WebAssembly.Module>;
}

export interface IDjvuOpenDocumentOptions {
    /** Index bytes (for indirect/rewritten bundled FORM:DJVM) or single-page FORM:DJVU bytes. */
    initBytes: Uint8Array;
    /** Optional synchronous component reader (Node fs.readSync or Worker FileReaderSync). */
    readComponentSync?: (name: string) => Uint8Array | null | false;
    /** Optional async component reader (browser MessagePort fallback). */
    readComponentAsync?: (name: string) => Promise<Uint8Array>;
}

export interface IDjvuDocument {
    getDocInfo(): Promise<IDjvuDocInfo>;
    getComponentDirectory(): Promise<IDjvuComponentDirectory | null>;
    getPageInfo(pageNumber: number): Promise<IDjvuPageInfo>;
    getPageStructure(pageNumber: number): Promise<IDjvuPageStructure>;
    getPageLayerSummary(pageNumber: number, defaultForegroundSubsample?: number): Promise<IDjvuPageLayerSummary>;
    renderPage(pageNumber: number, options?: IDjvuRenderPageOptions): Promise<IDjvuRenderedPage>;
    renderPageScoped<T>(
        pageNumber: number,
        options: IDjvuRenderPageOptions | undefined,
        consume: (rendered: IDjvuScopedRenderedPage) => T,
    ): Promise<T>;
    renderMaskPbm(pageNumber: number): Promise<Uint8Array | null>;
    renderBackgroundRgb(pageNumber: number): Promise<{
        width: number;
        height: number;
        rgb: Uint8Array;
    } | null>;
    renderPagePpm(
        pageNumber: number,
        options?: Omit<IDjvuRenderPageOptions, 'pixelFormat'>,
    ): Promise<{
        width: number;
        height: number;
        ppm: Uint8Array;
    } | null>;
    getOutline(): Promise<IDjvuOutlineRawItem[]>;
    getPageText(
        pageNumber: number,
        options?: {
            includeZones?: boolean;
            maxZones?: number;
        },
    ): Promise<IDjvuPageTextRaw>;
    pageHasText(pageNumber: number): Promise<boolean>;
    hasText(maxPages?: number): Promise<boolean>;
    getMetadata(): Promise<Record<string, string>>;
    clearCache(): void;
    close(): void;
}

export interface IDjvuEngine {
    openDocument(options: IDjvuOpenDocumentOptions): Promise<IDjvuDocument>;
    getHeapBytes(): number;
    /**
     * Linear memory since the last read: the most any bound instance reached,
     * including one disposed since, and what the live instance holds now.
     * Read at each request's end, before replying.
     */
    readMemorySample(): IWasmLinearMemorySample;
    dispose(): void;
}

function deriveLayerSubsample(pageWidth: number, pageHeight: number, layerWidth: number | null, layerHeight: number | null) {
    if (!layerWidth || !layerHeight || layerWidth <= 0 || layerHeight <= 0) {
        return null;
    }
    const sx = Math.max(1, Math.round(pageWidth / layerWidth));
    const sy = Math.max(1, Math.round(pageHeight / layerHeight));
    return Math.min(64, Math.max(1, Math.round((sx + sy) / 2)));
}

export function createDjvuEngine(source: IDjvuEngineSource): IDjvuEngine {
    let instancePromise: Promise<INativeWasmTool> | null = null;
    let liveInstance: INativeWasmTool | null = null;
    let nextDocId = 1;
    let generation = 0;
    let peakBytes = 0;
    const heapBytesOf = (tool: INativeWasmTool | null) => tool?.memory.buffer.byteLength ?? 0;
    const samplePeak = () => {
        peakBytes = Math.max(peakBytes, heapBytesOf(liveInstance));
    };
    const getInstance = () => {
        if (!instancePromise) {
            const pending = source.loadEngine().then((module) => {
                const tool = instantiateNativeWasmTool(module, { prefix: 'evb_djvu', runExport: 'run' });
                if (!tool) {
                    throw new Error('Invalid DjVu WASM module');
                }
                if (instancePromise !== pending) {
                    throw new Error('DjVu engine disposed');
                }
                liveInstance = tool;
                generation += 1;
                return tool;
            });
            instancePromise = pending;
            pending.catch(() => {
                if (instancePromise === pending) {
                    instancePromise = null;
                }
            });
        }
        return instancePromise;
    };
    return {
        async openDocument(options) {
            if (options.initBytes.byteLength > DJVU_MAX_LEGACY_BUNDLED_BYTES) {
                throw new RangeError('DjVu input exceeds limit');
            }
            const tool = await getInstance();
            const handle = nextDocId++;
            let closed = false;
            const invoke = (command: object, bytes?: Uint8Array) => {
                if (closed || tool !== liveInstance) {
                    throw new Error('DjVu document handle has been closed');
                }
                const header = encoder.encode(JSON.stringify({ handle, ...command }) + '\n');
                const result = callNativeWasmToolWithWriter(
                    tool,
                    {
                        label: 'DjVu',
                        maxRequestBytes: DJVU_MAX_COMPONENT_BYTES + 65536,
                        maxOutputBytes: 256 * 1024 * 1024 + 9,
                    },
                    header.length + (bytes?.length ?? 0),
                    (target) => {
                        target.set(header);
                        if (bytes) {
                            target.set(bytes, header.length);
                        }
                    },
                );
                if (result.status === 'failed') {
                    throw new Error(result.error.message);
                }
                return result.output;
            };
            invoke({ op: 'open' }, options.initBytes);
            let queue: Promise<unknown> = Promise.resolve();
            const request = (command: object) => {
                const run = async () => {
                    for (let i = 0; i <= MAX_COMPONENT_FETCH_RETRIES; i += 1) {
                        const output = invoke(command);
                        if (output.at(-1) !== 63) {
                            return output;
                        }
                        const name = utf8Decoder.decode(output.subarray(0, -1));
                        const bytes = options.readComponentSync?.(name) || (await options.readComponentAsync?.(name));
                        if (!bytes) {
                            throw new Error('DjVu component is unavailable: ' + name);
                        }
                        if (bytes.length > DJVU_MAX_COMPONENT_BYTES) {
                            throw new RangeError('DjVu component exceeds limit');
                        }
                        invoke({ op: 'provide', name }, bytes);
                    }
                    throw new Error('Exceeded DjVu component fetch limit');
                };
                const pending = queue.then(run, run);
                queue = pending.then(
                    () => undefined,
                    () => undefined,
                );
                return pending;
            };
            const callJson = async <T>(command: object, schema: v.GenericSchema<unknown, T>) => {
                const output = await request(command);
                return v.parse(schema, JSON.parse(utf8Decoder.decode(output)));
            };
            const doc: IDjvuDocument = {
                getDocInfo() {
                    return callJson({ op: 'info' }, DJVU_DOC_INFO_SCHEMA);
                },
                async getComponentDirectory() {
                    const info = await doc.getDocInfo();
                    if (info.files.length === 0) {
                        return null;
                    }
                    return {
                        names: info.files.map((file) => file.id || file.name),
                        flags: info.files.map((file) => DIRM_TYPE_FLAGS[file.type] ?? 0),
                    };
                },
                getPageInfo(pageNumber) {
                    return callJson({ op: 'page', page: pageNumber }, DJVU_PAGE_INFO_SCHEMA);
                },
                getPageStructure(pageNumber) {
                    return callJson({ op: 'structure', page: pageNumber }, DJVU_PAGE_STRUCTURE_SCHEMA);
                },
                async getPageLayerSummary(pageNumber, defaultForegroundSubsample = DJVU_COMPACT_FOREGROUND_SUBSAMPLE) {
                    const structure = await doc.getPageStructure(pageNumber);
                    const info = structure.info ?? (await doc.getPageInfo(pageNumber));
                    const width = info.width;
                    const height = info.height;
                    const dpi = info.dpi;
                    const rotation = structure.rotation;
                    const maskChunkBytes = structure.hasMask ? structure.maskBytes : null;
                    const hasBackground = Boolean(structure.background?.present);
                    const backgroundWidth = structure.background?.width ?? null;
                    const backgroundHeight = structure.background?.height ?? null;

                    let foreground = null;
                    if (maskChunkBytes !== null && maskChunkBytes >= DJVU_COMPACT_REAL_MASK_MIN_BYTES && structure.foreground?.present) {
                        const fgSubsample =
                            deriveLayerSubsample(width, height, structure.foreground.width, structure.foreground.height) ??
                            Math.max(1, Math.trunc(defaultForegroundSubsample));
                        const targetWidth = Math.max(1, Math.ceil(width / fgSubsample));
                        const targetHeight = Math.max(1, Math.ceil(height / fgSubsample));
                        foreground = await doc.renderPageScoped(
                            pageNumber,
                            {
                                mode: 'foreground',
                                pixelFormat: 'rgb',
                                targetWidth,
                                targetHeight,
                            },
                            (rendered) =>
                                rendered.present && rendered.bytes.byteLength > 0
                                    ? analyzeForegroundColorRaster(rendered.bytes, rendered.width, rendered.height, 3)
                                    : null,
                        );
                    }

                    return {
                        width,
                        height,
                        dpi,
                        rotation,
                        maskChunkBytes,
                        hasBackground,
                        backgroundWidth,
                        backgroundHeight,
                        foreground,
                    };
                },
                async renderPageScoped(pageNumber, renderOptions, consume) {
                    return consume(await doc.renderPage(pageNumber, renderOptions));
                },
                async renderPage(pageNumber, renderOptions = {}) {
                    const format = renderOptions.pixelFormat ?? 'rgba';
                    const output = await request({ op: 'render', page: pageNumber, options: { ...renderOptions, pixelFormat: format } });
                    if (output.length < 9) {
                        throw new Error('Truncated DjVu render result');
                    }
                    const trailer = new DataView(output.buffer, output.byteOffset + output.length - 9, 9);
                    const width = trailer.getUint32(0, true);
                    const height = trailer.getUint32(4, true);
                    const present = trailer.getUint8(8) === 1;
                    const stride = format === 'pbm' ? Math.ceil(width / 8) : width * (format === 'rgb' ? 3 : 4);
                    if (output.length - 9 !== (present ? height * stride : 0)) {
                        throw new Error('Invalid DjVu raster length');
                    }
                    return { width, height, present, format, bytes: output.subarray(0, -9) };
                },
                renderMaskPbm(pageNumber) {
                    return doc.renderPageScoped(
                        pageNumber,
                        {
                            mode: 'mask',
                            pixelFormat: 'pbm',
                        },
                        (rendered) =>
                            rendered.present && rendered.bytes.byteLength > 0
                                ? encodePbmP4(rendered.width, rendered.height, rendered.bytes)
                                : null,
                    );
                },
                async renderBackgroundRgb(pageNumber) {
                    const structure = await doc.getPageStructure(pageNumber);
                    if (!structure.background?.present) {
                        return null;
                    }
                    const pageInfo = structure.info ?? (await doc.getPageInfo(pageNumber));
                    const bgSubsample =
                        deriveLayerSubsample(pageInfo.width, pageInfo.height, structure.background.width, structure.background.height) ?? 1;
                    const targetWidth = Math.max(1, Math.ceil(pageInfo.width / bgSubsample));
                    const targetHeight = Math.max(1, Math.ceil(pageInfo.height / bgSubsample));
                    const rendered = await doc.renderPage(pageNumber, {
                        mode: 'background',
                        pixelFormat: 'rgb',
                        targetWidth,
                        targetHeight,
                    });
                    if (!rendered.present || rendered.bytes.byteLength === 0) {
                        return null;
                    }
                    return {
                        width: rendered.width,
                        height: rendered.height,
                        rgb: rendered.bytes,
                    };
                },
                renderPagePpm(pageNumber, renderOptions = {}) {
                    return doc.renderPageScoped(
                        pageNumber,
                        {
                            ...renderOptions,
                            pixelFormat: 'rgb',
                        },
                        (rendered) =>
                            rendered.present && rendered.bytes.byteLength > 0
                                ? {
                                      width: rendered.width,
                                      height: rendered.height,
                                      ppm: encodePpmP6(rendered.width, rendered.height, rendered.bytes),
                                  }
                                : null,
                    );
                },
                getOutline() {
                    return request({ op: 'outline' }).then(decodeDjvuOutline);
                },
                getPageText(pageNumber, textOptions = {}) {
                    const limit = textOptions.includeZones === false ? 0 : (textOptions.maxZones ?? DJVU_SEARCH_MAX_PAGE_ZONES);
                    return callJson({ op: 'text', page: pageNumber, limit }, DJVU_PAGE_TEXT_RAW_SCHEMA);
                },
                pageHasText(pageNumber) {
                    return callJson({ op: 'hasText', page: pageNumber }, v.boolean());
                },
                async hasText(maxPages) {
                    const info = await doc.getDocInfo();
                    const limit = maxPages === undefined ? info.pageCount : Math.min(info.pageCount, maxPages);
                    for (let page = 1; page <= limit; page += 1) {
                        if (await doc.pageHasText(page)) {
                            return true;
                        }
                    }
                    return false;
                },
                getMetadata() {
                    return callJson({ op: 'metadata' }, DJVU_METADATA_SCHEMA);
                },
                clearCache() {
                    if (!closed && tool === liveInstance) {
                        invoke({ op: 'clear' });
                    }
                },
                close() {
                    if (!closed && tool === liveInstance) {
                        invoke({ op: 'close' });
                    }
                    closed = true;
                },
            };
            return doc;
        },
        getHeapBytes() {
            return heapBytesOf(liveInstance);
        },
        readMemorySample() {
            samplePeak();
            const retainedLinearBytes = heapBytesOf(liveInstance);
            const sample: IWasmLinearMemorySample = {
                peakLinearBytes: peakBytes,
                retainedLinearBytes,
                generation,
                scope: 'djvu',
            };
            peakBytes = retainedLinearBytes;
            return sample;
        },
        dispose() {
            // The capacity reached counts toward this request's sample even though the instance is dropped.
            samplePeak();
            liveInstance = null;
            instancePromise = null;
        },
    };
}
