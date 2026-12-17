import type { TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { getErrorMessage } from '@app/utils/error';
import type {
    IBrowserPdfCombineInput,
    IBrowserPdfCombinePageSize,
    IBrowserPdfCombineWasmImagePreprocessing,
    IBrowserPdfCombineWasmPageSpec,
    TBrowserPdfCombineWasmPageKind,
} from '@contracts/browserPdfCombineWorker';
import { getBrowserFileExtension } from '@app/platform/browser-api/browserPlatformHelpers';
import { callImageCombineInMemory, loadImageCombineHostWasm } from '@app/platform/browser-api/browserPdfImageCombineHost';
import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import { PDF_COMBINE_OUTPUT_POLICY } from '@contracts/pdfCombineOutputPolicy';
import { BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS, BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES } from '@contracts/browserPdfCombineWorker';
import { createBrowserPdfCombineOutputErrorEnvelope } from '@app/platform/browser-api/browserPdfCombineLimits';

const REQUEST_MAGIC = 'EPIC';
const REQUEST_VERSION = 1;
const REQUEST_VERSION_FLAT_PAGE_SIZES = 2;
const REQUEST_VERSION_PAGE_SPECS = 4;
const REQUEST_VERSION_PAGE_TRANSFORMS = 5;
const REQUEST_VERSION_COMPACT_MANIFEST = 6;
const REQUEST_VERSION_IMAGE_PAGE_WIDTH_ENVELOPE = 7;
const WASM_PAGE_KIND_CODES: Record<TBrowserPdfCombineWasmPageKind, number> = {
    image: 1,
    mask: 2,
    layered: 3,
    'layered-color': 4,
    'image-bw': 5,
    'image-jpeg-with-flate-fallback': 6,
};
const DEFAULT_DPI = 0;
const MAX_TIFF_FRAMES = 250;
const REQUEST_HEADER_BYTES = 4 + 6 * 4;
const V7_ENVELOPE_EXTRA_BYTES = 4 + 8;
const INPUT_HEADER_BYTES = 8;
const V2_INPUT_OPTIONS_BYTES = 4 * 4 + 2 * 8;
const PAGE_SPEC_HEADER_BYTES = 4 + 2 * 8 + 2 * 4;
const PAGE_SPEC_TRANSFORM_HEADER_BYTES = PAGE_SPEC_HEADER_BYTES + 4;
const PAGE_SPEC_FOREGROUND_COLOR_BYTES = 3 * 4;
const WASM_IMAGE_EXTENSIONS = new Set(['.bmp', '.gif', '.jpeg', '.jpg', '.jp2', '.pgm', '.png', '.ppm', '.tif', '.tiff', '.webp']);
const WASM_PREPROCESSABLE_IMAGE_EXTENSIONS = new Set(['.pgm', '.ppm']);
const WASM_LAYER_IMAGE_EXTENSIONS = new Set(['.jpeg', '.jpg', '.pgm', '.png', '.ppm']);
const WASM_MASK_EXTENSIONS = new Set(['.pbm']);
const WASM_GRAY_RENDER_EXTENSIONS = new Set(['.pgm']);

export interface ITryCombineImageInputsWasmOptions extends IBrowserPdfCombineWasmImagePreprocessing {
    /**
     * Optional per-input page sizes encoded with V2 (`FramePolicy::All`).
     * Nullish entries encode `(0, 0)` so the combiner keeps each neighbor's
     * default sizing and multi-frame expansion (e.g. multi-page TIFF).
     */
    flatPageSizes?: ReadonlyArray<IBrowserPdfCombinePageSize | null | undefined>;
    /** Target displayed page width in PDF points for image pages (wraps inner V1..=V5 in V7). */
    imagePageWidthPoints?: number;
}

export type TBrowserPdfCombineWasmOutcome =
    | {
          status: 'success';
          data: Uint8Array;
      }
    | { status: 'unsupported' | 'unavailable' }
    | {
          status: 'fatal';
          error: INativeErrorEnvelope;
      };

function hasNetpbmJpegProcessing(options: IBrowserPdfCombineWasmImagePreprocessing | undefined) {
    return (options?.ppiCap ?? 0) > 0 || (options?.jpegQuality ?? 0) > 0;
}

function isSupportedGenericImageInput(input: IBrowserPdfCombineInput) {
    return WASM_IMAGE_EXTENSIONS.has(getBrowserFileExtension(input.fileName));
}

function isSupportedPreprocessableImageInput(input: IBrowserPdfCombineInput) {
    return WASM_PREPROCESSABLE_IMAGE_EXTENSIONS.has(getBrowserFileExtension(input.fileName));
}

function isSupportedLayerColorInput(input: IBrowserPdfCombineInput | undefined) {
    return Boolean(input && WASM_LAYER_IMAGE_EXTENSIONS.has(getBrowserFileExtension(input.fileName)));
}

function isSupportedMaskInput(input: IBrowserPdfCombineInput | undefined) {
    return Boolean(input && WASM_MASK_EXTENSIONS.has(getBrowserFileExtension(input.fileName)));
}

function pageSpecInputs(spec: IBrowserPdfCombineWasmPageSpec): IBrowserPdfCombineInput[] {
    switch (spec.kind) {
        case 'image':
        case 'image-bw':
        case 'image-jpeg-with-flate-fallback':
            return spec.image ? [spec.image] : [];
        case 'mask':
            return spec.mask ? [spec.mask] : [];
        case 'layered':
            return spec.background && spec.mask ? [spec.background, spec.mask] : [];
        case 'layered-color':
            return spec.background && spec.mask ? [spec.background, spec.mask] : [];
    }
}

function isValidForegroundColor(value: readonly number[] | undefined) {
    return value?.length === 3 && value.every((channel) => Number.isInteger(channel) && channel >= 0 && channel <= 255);
}

function canUsePageSpec(spec: IBrowserPdfCombineWasmPageSpec) {
    if (spec.kind === 'image') {
        if (!spec.image) {
            return false;
        }
        return (spec.ppiCap ?? 0) > 0 || (spec.jpegQuality ?? 0) > 0
            ? isSupportedPreprocessableImageInput(spec.image)
            : isSupportedGenericImageInput(spec.image);
    }
    if (spec.kind === 'image-bw') {
        return WASM_GRAY_RENDER_EXTENSIONS.has(getBrowserFileExtension(spec.image.fileName));
    }
    if (spec.kind === 'image-jpeg-with-flate-fallback') {
        return isSupportedPreprocessableImageInput(spec.image);
    }
    if (spec.kind === 'mask') {
        return isSupportedMaskInput(spec.mask);
    }
    if (spec.kind === 'layered') {
        return isSupportedLayerColorInput(spec.background) && isSupportedMaskInput(spec.mask);
    }
    return isSupportedLayerColorInput(spec.background) && isSupportedMaskInput(spec.mask) && isValidForegroundColor(spec.foregroundColor);
}

function shouldBuildGeneratedImagePageSpecs(
    inputs: IBrowserPdfCombineInput[],
    options: IBrowserPdfCombineWasmImagePreprocessing | undefined,
) {
    return inputs.length > 0 && Boolean(options && (hasNetpbmJpegProcessing(options) || (options.pageSizes?.length ?? 0) > 0));
}

function resolveRequestPageSpecs(
    inputs: IBrowserPdfCombineInput[],
    options: IBrowserPdfCombineWasmImagePreprocessing | undefined,
): IBrowserPdfCombineWasmPageSpec[] | null {
    if (options?.pageSpecs?.length) {
        return options.pageSpecs;
    }
    if (!shouldBuildGeneratedImagePageSpecs(inputs, options)) {
        return null;
    }
    if (!options?.pageSizes || options.pageSizes.length < inputs.length) {
        return null;
    }
    const pageSizes = options.pageSizes;

    const specs: IBrowserPdfCombineWasmPageSpec[] = [];
    for (const [index, input] of inputs.entries()) {
        const pageSize = pageSizes[index];
        if (!pageSize) {
            return null;
        }
        specs.push({
            kind: 'image',
            pageSize,
            ...(options.jpegQuality === undefined ? {} : { jpegQuality: options.jpegQuality }),
            ...(options.ppiCap === undefined ? {} : { ppiCap: options.ppiCap }),
            image: input,
        });
    }
    return specs;
}

function canUsePdfImageCombineWasm(inputs: IBrowserPdfCombineInput[], options: ITryCombineImageInputsWasmOptions | undefined) {
    if (typeof WebAssembly === 'undefined' || typeof fetch !== 'function') {
        return false;
    }
    if (options?.compactManifestLines !== undefined) {
        if (options.imagePageWidthPoints !== undefined) {
            return false;
        }
        return options.compactManifestLines.length > 0 && new Set(inputs.map((input) => input.fileName)).size === inputs.length;
    }
    const pageSpecs = resolveRequestPageSpecs(inputs, options);
    if (pageSpecs) {
        return pageSpecs.length > 0 && pageSpecs.every(canUsePageSpec);
    }
    return inputs.length > 0 && inputs.every(isSupportedGenericImageInput);
}

function getEncodedName(input: IBrowserPdfCombineInput, encoder: TextEncoder) {
    return encoder.encode(input.fileName);
}

interface IEncodedWasmInput {
    input: IBrowserPdfCombineInput;
    name: Uint8Array;
}

function resolvePageSpecRequestVersion(pageSpecs: IBrowserPdfCombineWasmPageSpec[]) {
    return pageSpecs.some((spec) => spec.rotationDegrees !== undefined) ? REQUEST_VERSION_PAGE_TRANSFORMS : REQUEST_VERSION_PAGE_SPECS;
}

function hasFlatPageSizeOverrides(
    inputs: IBrowserPdfCombineInput[],
    options: ITryCombineImageInputsWasmOptions | undefined,
): options is ITryCombineImageInputsWasmOptions & { flatPageSizes: ReadonlyArray<IBrowserPdfCombinePageSize | null | undefined> } {
    return (
        inputs.length > 0 &&
        Boolean(options?.flatPageSizes && options.flatPageSizes.length >= inputs.length && options.flatPageSizes.some(Boolean))
    );
}

function getV1RequestLength(inputs: IBrowserPdfCombineInput[], encodedNames: Uint8Array[]) {
    return inputs.reduce(
        (total, input, index) => total + INPUT_HEADER_BYTES + (encodedNames[index]?.byteLength ?? 0) + input.data.byteLength,
        REQUEST_HEADER_BYTES,
    );
}

function getV2RequestLength(inputs: IBrowserPdfCombineInput[], encodedNames: Uint8Array[]) {
    return getV1RequestLength(inputs, encodedNames) + inputs.length * V2_INPUT_OPTIONS_BYTES;
}

function getV4RequestLength(pageSpecs: IBrowserPdfCombineWasmPageSpec[], encodedPageInputs: IEncodedWasmInput[][], version: number) {
    return encodedPageInputs.reduce(
        (total, inputs, index) =>
            total +
            (version === REQUEST_VERSION_PAGE_TRANSFORMS ? PAGE_SPEC_TRANSFORM_HEADER_BYTES : PAGE_SPEC_HEADER_BYTES) +
            (pageSpecs[index]?.kind === 'layered-color' ? PAGE_SPEC_FOREGROUND_COLOR_BYTES : 0) +
            inputs.reduce((pageTotal, input) => pageTotal + INPUT_HEADER_BYTES + input.name.byteLength + input.input.data.byteLength, 0),
        REQUEST_HEADER_BYTES,
    );
}

function isValidImagePageWidthPoints(value: number) {
    return Number.isFinite(value) && value > 0;
}

function getV7EnvelopeExtraBytes(imagePageWidthPoints: number | undefined) {
    if (imagePageWidthPoints === undefined) {
        return 0;
    }
    if (!isValidImagePageWidthPoints(imagePageWidthPoints)) {
        throw new Error('Invalid image page width points');
    }
    return V7_ENVELOPE_EXTRA_BYTES;
}

function getWasmRequestLength(inputs: IBrowserPdfCombineInput[], options: ITryCombineImageInputsWasmOptions | undefined) {
    const envelopeExtraBytes = getV7EnvelopeExtraBytes(options?.imagePageWidthPoints);
    if (options?.compactManifestLines !== undefined) {
        if (options.imagePageWidthPoints !== undefined) {
            throw new Error(`Unsupported image-combine WASM V7 inner version: ${REQUEST_VERSION_COMPACT_MANIFEST}`);
        }
        const encoder = new TextEncoder();
        return (
            getV1RequestLength(
                inputs,
                inputs.map((input) => getEncodedName(input, encoder)),
            ) +
            4 +
            options.compactManifestLines.reduce((total, line) => total + 4 + encoder.encode(line).byteLength, 0)
        );
    }
    const pageSpecs = resolveRequestPageSpecs(inputs, options);
    if (pageSpecs) {
        const encoder = new TextEncoder();
        const encodedPageInputs = pageSpecs.map((spec) =>
            pageSpecInputs(spec).map((input) => ({
                input,
                name: getEncodedName(input, encoder),
            })),
        );
        return getV4RequestLength(pageSpecs, encodedPageInputs, resolvePageSpecRequestVersion(pageSpecs)) + envelopeExtraBytes;
    }
    const encoder = new TextEncoder();
    const encodedNames = inputs.map((input) => getEncodedName(input, encoder));
    if (hasFlatPageSizeOverrides(inputs, options)) {
        return getV2RequestLength(inputs, encodedNames) + envelopeExtraBytes;
    }
    return getV1RequestLength(inputs, encodedNames) + envelopeExtraBytes;
}

function writeU32(view: DataView, offset: number, value: number) {
    view.setUint32(offset, value, true);
    return offset + 4;
}

function writeF64(view: DataView, offset: number, value: number) {
    view.setFloat64(offset, value, true);
    return offset + 8;
}

function integerOrDefault(value: number | undefined, defaultValue: number) {
    return typeof value === 'number' && Number.isInteger(value) ? value : defaultValue;
}

function boundedU32OrDefault(value: number | undefined, defaultValue: number) {
    const integer = integerOrDefault(value, defaultValue);
    return Math.min(0xffffffff, Math.max(0, integer));
}

function isValidPageSize(pageSize: IBrowserPdfCombinePageSize | undefined) {
    if (
        !pageSize ||
        !Number.isFinite(pageSize.widthPoints) ||
        !Number.isFinite(pageSize.heightPoints) ||
        pageSize.widthPoints <= 0 ||
        pageSize.heightPoints <= 0
    ) {
        return false;
    }
    return true;
}

function writeRequestHeader(request: Uint8Array, view: DataView, version: number, itemCount: number, imagePageWidthPoints?: number) {
    const encoder = new TextEncoder();
    let offset = 0;

    request.set(encoder.encode(REQUEST_MAGIC), offset);
    offset += REQUEST_MAGIC.length;
    if (imagePageWidthPoints !== undefined) {
        if (version < REQUEST_VERSION || version > REQUEST_VERSION_PAGE_TRANSFORMS) {
            throw new Error(`Unsupported image-combine WASM V7 inner version: ${version}`);
        }
        if (!isValidImagePageWidthPoints(imagePageWidthPoints)) {
            throw new Error('Invalid image page width points');
        }
        offset = writeU32(view, offset, REQUEST_VERSION_IMAGE_PAGE_WIDTH_ENVELOPE);
        offset = writeU32(view, offset, version);
        offset = writeF64(view, offset, imagePageWidthPoints);
    } else {
        offset = writeU32(view, offset, version);
    }
    offset = writeU32(view, offset, DEFAULT_DPI);
    // Desktop's file-backed assembler has no page cap; the request frame and
    // the allocation that must hold the output bound the job here.
    offset = writeU32(view, offset, 0xffff_ffff);
    offset = writeU32(view, offset, BROWSER_PDF_COMBINE_MAX_IMAGE_PIXELS);
    offset = writeU32(view, offset, MAX_TIFF_FRAMES);
    offset = writeU32(view, offset, itemCount);
    return offset;
}

function writeInput(request: Uint8Array, view: DataView, offset: number, input: IEncodedWasmInput) {
    offset = writeU32(view, offset, input.name.byteLength);
    offset = writeU32(view, offset, input.input.data.byteLength);
    request.set(input.name, offset);
    offset += input.name.byteLength;
    request.set(input.input.data, offset);
    return offset + input.input.data.byteLength;
}

function buildV1WasmRequest(inputs: IBrowserPdfCombineInput[], imagePageWidthPoints?: number) {
    const encoder = new TextEncoder();
    const encodedNames = inputs.map((input) => getEncodedName(input, encoder));
    const request = new Uint8Array(getV1RequestLength(inputs, encodedNames) + getV7EnvelopeExtraBytes(imagePageWidthPoints));
    const view = new DataView(request.buffer);
    let offset = writeRequestHeader(request, view, REQUEST_VERSION, inputs.length, imagePageWidthPoints);

    for (const [index, input] of inputs.entries()) {
        const name = encodedNames[index];
        if (name === undefined) {
            throw new Error('Missing encoded PDF combine input name');
        }
        offset = writeInput(request, view, offset, {
            input,
            name,
        });
    }

    return request;
}

function buildV2WasmRequest(
    inputs: IBrowserPdfCombineInput[],
    flatPageSizes: ReadonlyArray<IBrowserPdfCombinePageSize | null | undefined>,
    imagePageWidthPoints?: number,
) {
    const encoder = new TextEncoder();
    const encodedNames = inputs.map((input) => getEncodedName(input, encoder));
    const request = new Uint8Array(getV2RequestLength(inputs, encodedNames) + getV7EnvelopeExtraBytes(imagePageWidthPoints));
    const view = new DataView(request.buffer);
    let offset = writeRequestHeader(request, view, REQUEST_VERSION_FLAT_PAGE_SIZES, inputs.length, imagePageWidthPoints);

    for (const [index, input] of inputs.entries()) {
        const name = encodedNames[index];
        if (name === undefined) {
            throw new Error('Missing encoded PDF combine input name');
        }
        const pageSize = flatPageSizes[index];
        if (pageSize !== null && pageSize !== undefined && !isValidPageSize(pageSize)) {
            throw new Error('Invalid WASM page spec size');
        }
        offset = writeU32(view, offset, 0); // target_ppi
        offset = writeU32(view, offset, 1); // max_scale (minimum 1 in V2 ABI)
        offset = writeU32(view, offset, 0); // dark_speckle_area
        offset = writeU32(view, offset, 0); // jpeg_quality
        offset = writeF64(view, offset, pageSize ? pageSize.widthPoints : 0);
        offset = writeF64(view, offset, pageSize ? pageSize.heightPoints : 0);
        offset = writeInput(request, view, offset, {
            input,
            name,
        });
    }

    return request;
}

function buildV3WasmRequest(pageSpecs: IBrowserPdfCombineWasmPageSpec[], options?: ITryCombineImageInputsWasmOptions) {
    const encoder = new TextEncoder();
    const encodedPageInputs = pageSpecs.map((spec) =>
        pageSpecInputs(spec).map((input) => ({
            input,
            name: getEncodedName(input, encoder),
        })),
    );
    const version = resolvePageSpecRequestVersion(pageSpecs);
    const request = new Uint8Array(
        getV4RequestLength(pageSpecs, encodedPageInputs, version) + getV7EnvelopeExtraBytes(options?.imagePageWidthPoints),
    );
    const view = new DataView(request.buffer);
    let offset = writeRequestHeader(request, view, version, pageSpecs.length, options?.imagePageWidthPoints);

    for (const [index, spec] of pageSpecs.entries()) {
        if (!isValidPageSize(spec.pageSize)) {
            throw new Error('Invalid WASM page spec size');
        }
        offset = writeU32(view, offset, WASM_PAGE_KIND_CODES[spec.kind]);
        offset = writeF64(view, offset, spec.pageSize.widthPoints);
        offset = writeF64(view, offset, spec.pageSize.heightPoints);
        // The Optimize kinds carry exactly their own options, never the request defaults.
        const ownsOptions = spec.kind === 'image-bw' || spec.kind === 'image-jpeg-with-flate-fallback';
        offset = writeU32(
            view,
            offset,
            ownsOptions
                ? boundedU32OrDefault(spec.jpegQuality, 0)
                : boundedU32OrDefault(spec.jpegQuality, integerOrDefault(options?.jpegQuality, 0)),
        );
        offset = writeU32(view, offset, ownsOptions ? 0 : boundedU32OrDefault(spec.ppiCap, integerOrDefault(options?.ppiCap, 0)));
        if (version === REQUEST_VERSION_PAGE_TRANSFORMS) {
            const rotationDegrees = spec.rotationDegrees ?? 0;
            if (![0, 90, 180, 270, 360, 450, 540, 630].includes(rotationDegrees)) {
                throw new Error('Invalid WASM page spec rotation');
            }
            offset = writeU32(view, offset, rotationDegrees);
        }
        for (const input of encodedPageInputs[index] ?? []) {
            offset = writeInput(request, view, offset, input);
        }
        if (spec.kind === 'layered-color') {
            const color = spec.foregroundColor ?? [0, 0, 0];
            offset = writeU32(view, offset, boundedU32OrDefault(color[0], 0));
            offset = writeU32(view, offset, boundedU32OrDefault(color[1], 0));
            offset = writeU32(view, offset, boundedU32OrDefault(color[2], 0));
        }
    }

    return request;
}

/**
 * Version 6: the desktop compact manifest lines, one page each, whose planes
 * name the inputs carried as attachments.
 */
function buildCompactManifestWasmRequest(inputs: IBrowserPdfCombineInput[], lines: readonly string[]) {
    const encoder = new TextEncoder();
    const encodedNames = inputs.map((input) => getEncodedName(input, encoder));
    const encodedLines = lines.map((line) => encoder.encode(line));
    const request = new Uint8Array(
        getV1RequestLength(inputs, encodedNames) + 4 + encodedLines.reduce((total, line) => total + 4 + line.byteLength, 0),
    );
    const view = new DataView(request.buffer);
    let offset = writeRequestHeader(request, view, REQUEST_VERSION_COMPACT_MANIFEST, lines.length);
    offset = writeU32(view, offset, inputs.length);
    for (const [index, input] of inputs.entries()) {
        offset = writeInput(request, view, offset, {
            input,
            name: encodedNames[index]!,
        });
    }
    for (const line of encodedLines) {
        offset = writeU32(view, offset, line.byteLength);
        request.set(line, offset);
        offset += line.byteLength;
    }
    return request;
}

function buildWasmRequest(inputs: IBrowserPdfCombineInput[], options?: ITryCombineImageInputsWasmOptions) {
    if (options?.compactManifestLines !== undefined) {
        if (options.imagePageWidthPoints !== undefined) {
            throw new Error(`Unsupported image-combine WASM V7 inner version: ${REQUEST_VERSION_COMPACT_MANIFEST}`);
        }
        return buildCompactManifestWasmRequest(inputs, options.compactManifestLines);
    }
    const pageSpecs = resolveRequestPageSpecs(inputs, options);
    if (pageSpecs) {
        return buildV3WasmRequest(pageSpecs, options);
    }
    if (hasFlatPageSizeOverrides(inputs, options)) {
        return buildV2WasmRequest(inputs, options.flatPageSizes, options.imagePageWidthPoints);
    }
    return buildV1WasmRequest(inputs, options?.imagePageWidthPoints);
}

function throwIfAborted(signal: AbortSignal | undefined) {
    if (!signal?.aborted) {
        return;
    }
    const error = new Error(signal.reason instanceof Error ? signal.reason.message : 'Browser PDF combine was canceled');
    error.name = 'AbortError';
    throw error;
}

function createWasmRequestTooLargeOutcome(): Extract<TBrowserPdfCombineWasmOutcome, { status: 'fatal' }> {
    return {
        status: 'fatal',
        error: {
            code: PDF_COMBINE_OUTPUT_POLICY.tooLargeCode,
            message: 'Image combine WASM request exceeds the admission ceiling',
        },
    };
}

export async function tryCombineImageInputsWithWasm(
    inputs: IBrowserPdfCombineInput[],
    options?: ITryCombineImageInputsWasmOptions,
    signal?: AbortSignal,
    observeIdentity?: TObserveWasmIdentity,
): Promise<TBrowserPdfCombineWasmOutcome> {
    throwIfAborted(signal);
    if (!canUsePdfImageCombineWasm(inputs, options)) {
        return { status: 'unsupported' };
    }

    let estimatedRequestLength: number;
    try {
        estimatedRequestLength = getWasmRequestLength(inputs, options);
    } catch (error) {
        return {
            status: 'fatal',
            error: {
                code: 'invalid-request',
                message: error instanceof Error ? error.message : 'Invalid image combine WASM request',
            },
        };
    }
    if (
        !Number.isSafeInteger(estimatedRequestLength) ||
        estimatedRequestLength <= 0 ||
        estimatedRequestLength > BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES
    ) {
        return createWasmRequestTooLargeOutcome();
    }

    const tool = await loadImageCombineHostWasm().catch(() => null);
    throwIfAborted(signal);
    if (!tool) {
        return { status: 'unavailable' };
    }
    await observeIdentity?.(tool.digest);

    let request: Uint8Array;
    try {
        request = buildWasmRequest(inputs, options);
    } catch (error) {
        return {
            status: 'fatal',
            error: {
                code: 'native-failure',
                message: getErrorMessage(error),
            },
        };
    }
    if (request.byteLength === 0 || request.byteLength > BROWSER_PDF_COMBINE_MAX_REQUEST_BYTES) {
        return createWasmRequestTooLargeOutcome();
    }

    const called = callImageCombineInMemory(tool, request);
    if (called.status === 'succeeded') {
        return {
            status: 'success',
            data: called.output,
        };
    }
    if (called.error.code === 'invalid-request' && called.error.message.endsWith('returned an invalid output envelope')) {
        return {
            status: 'fatal',
            error: createBrowserPdfCombineOutputErrorEnvelope(),
        };
    }
    // This runs in the combine worker, where BrowserLogger has no renderer log
    // sink and would bundle the platform bridge into the worker.
    console.warn('[browser-wasm] PDF image combine WASM failed', {
        error: called.error.message,
        code: called.error.code,
    });
    return {
        status: 'fatal',
        error: called.error,
    };
}
