import { normalizeTextBoxes } from '@contracts/nativePdfTextBoxAppearance';
import {
    PDF_NATIVE_MUTATION_LIMITS,
    fail,
    isNativeF32,
    normalizeOptionalString,
    normalizeOptionalTimestamp,
    type IPdfNativeValidationOptions,
} from '@contracts/nativePdfMutationAdmission';
import { decodeBookmarkSourceIntent } from '@contracts/pdfBookmarkEntry';
import type { Merge, SetRequired, Simplify } from 'type-fest';
import type {
    IManagedTempFileHandle,
    IPdfNativeAnnotationDelete,
    IPdfNativeBookmarksMutation,
    IPdfNativeFreeTextNote,
    IPdfNativeFreeTextNoteMarkerRect,
    IPdfNativeMarkupMarkerRect,
    IPdfNativeMarkupSubtypeHint,
    IPdfNativeMutationSet,
    IPdfNativeOpeningPageMutation,
    IPdfNativePageCropMutation,
    IPdfNativePageLabelRange,
    IPdfNativePageLabelsMutation,
    IPdfNativePageRotationMutation,
    IPdfNativePlacedImage,
    IPdfNativePlacedImageGeometryUpdate,
    IPdfNativeShapeAnnotation,
    IPdfNativeShapePoint,
    IPdfNativeShapesMutation,
    IPdfNoteGeometryUpdate,
    IPdfNoteTextUpdate,
} from '@contracts/electronApiDocuments';
import { MANAGED_TEMP_FILE_HANDLE_SCHEMA } from '@contracts/electronApiDocuments';
import { PDF_NATIVE_IDENTITY_BINDING_LIMITS } from '@contracts/nativePdfIdentityBindings';
import { isPdfDateString } from '@contracts/pdfDateString';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import {
    PDF_ANNOTATION_LINE_END_STYLES,
    PDF_ANNOTATION_MARKUP_SUBTYPES,
    PDF_ANNOTATION_SHAPE_PDF_SUBTYPES,
    PDF_ANNOTATION_SHAPE_TYPES,
} from '@contracts/annotations';
import { isPdfNativeNormalizedBoxInsidePageBounds, isPdfNativeNormalizedRectInsidePageBounds } from '@contracts/nativePdfPageBounds';
import { requirePageIndex } from '@contracts/pageNumbers';
import { MAX_PDF_OBJECT_GENERATION } from '@contracts/pdfAnnotationRefs';
import { PAGE_LABEL_MAX_NATIVE_START_NUMBER, PDF_PAGE_LABEL_STYLE_VALUES } from '@contracts/pdfPageLabels';
import { isOneOf, isRecord } from '@contracts/runtimeGuards';
import { requireEpochMs } from '@contracts/timestamps';
import { parseDocumentRef } from '@contracts/documentRef';
import * as v from 'valibot';

export const PDF_NATIVE_MUTATION_ENUM_VALUES = {
    pageLabelStyles: PDF_PAGE_LABEL_STYLE_VALUES,
    shapeTypes: PDF_ANNOTATION_SHAPE_TYPES,
    shapePdfSubtypes: PDF_ANNOTATION_SHAPE_PDF_SUBTYPES,
    shapeLineEndStyles: PDF_ANNOTATION_LINE_END_STYLES,
    markupSubtypes: PDF_ANNOTATION_MARKUP_SUBTYPES,
} as const;

export type IPdfNativePlacedImageNativeToolPayload = Simplify<
    Omit<SetRequired<IPdfNativePlacedImage, 'rotationDegrees'>, 'source'> & {
        bytesPath?: string;
        byteLength: number;
        sha256: string;
    }
>;

export type TPdfNativeMutationSetNativeToolPayload = Simplify<
    Merge<
        Omit<IPdfNativeMutationSet, 'originalAppearanceSource'>,
        {
            continuation?: IPdfNativeMutationContinuation;
            placedImages?: IPdfNativePlacedImageNativeToolPayload[];
        }
    >
>;

export type TPdfNativeMutationContinuationFamily =
    | 'notes'
    | 'textBoxes'
    /** @deprecated Accepted for continuations produced before the text-box rename. */
    | 'freeTextEditors'
    | 'pageRotations'
    | 'pageCrops'
    | 'pageCropRemovals'
    | 'pageLabels'
    | 'bookmarks'
    | 'shapes'
    | 'markup'
    | 'placedImages';

export interface IPdfNativeMutationContinuation {
    family: TPdfNativeMutationContinuationFamily;
    chunkIndex: number;
    chunkCount: number;
    bookmarkPath?: number[];
}

interface IPdfNativeNoteTextUpdateValidationOptions extends IPdfNativeValidationOptions {
    allowEmpty?: boolean;
}

interface IPdfNativeBookmarkState {
    count: number;
    depth: number;
}

interface IPdfNativeShapePointState {
    count: number;
}

interface IPdfNativeShapeSetState extends IPdfNativeShapePointState {
    strokeCount: number;
}

interface IPdfNativePlacedImageByteState {
    totalBytes: number;
}

function normalizePlacedImageBox(value: Record<string, unknown>, label: string, options: IPdfNativeValidationOptions) {
    const coordinate = (key: string) => {
        const item = value[key];
        if (typeof item !== 'number' || !isNativeF32(item)) {
            fail(`${label}.${key} must be a finite native number`, options);
        }
        return item;
    };
    const x = coordinate('x');
    const y = coordinate('y');
    const width = coordinate('width');
    const height = coordinate('height');
    if (
        width <= 0 ||
        height <= 0 ||
        x + width / 2 < 0 ||
        x + width / 2 > 1 ||
        y + height / 2 < 0 ||
        y + height / 2 > 1 ||
        ((value.rotationDegrees ?? 0) === 0 &&
            !isPdfNativeNormalizedBoxInsidePageBounds({
                x,
                y,
                width,
                height,
            }))
    ) {
        fail(`${label} must fit inside the normalized page bounds after rotation`, options);
    }
    // Rotation uses physical page dimensions. The native writer validates
    // the painted corners once it resolves the target page.
    return {
        x,
        y,
        width,
        height,
    };
}

function normalizePlacedImageGeometryUpdates(
    value: unknown,
    label: string,
    options: IPdfNativeValidationOptions,
): IPdfNativePlacedImageGeometryUpdate[] {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.placedImageGeometryUpdates) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.placedImageGeometryUpdates} updates`, options);
    }
    return value.map((item, index) => {
        if (!isRecord(item)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const pageIndex = item.pageIndex;
        if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
            fail(`${label}[${index}].pageIndex must be a non-negative safe integer`, options);
        }
        const annotationId =
            item.annotationId === undefined
                ? undefined
                : normalizeOptionalString(
                      item.annotationId,
                      `${label}[${index}].annotationId`,
                      options,
                      PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
                  );
        const stableKey =
            item.stableKey === undefined
                ? undefined
                : normalizeOptionalString(
                      item.stableKey,
                      `${label}[${index}].stableKey`,
                      options,
                      PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
                  );
        if (stableKey !== undefined && (stableKey === null || stableKey.trim().length === 0)) {
            fail(`${label}[${index}].stableKey must be a non-empty string`, options);
        }
        const { x, y, width, height } = normalizePlacedImageBox(item, `${label}[${index}]`, options);
        const rotationDegrees = item.rotationDegrees;
        if (
            rotationDegrees !== undefined &&
            rotationDegrees !== null &&
            (typeof rotationDegrees !== 'number' || !isNativeF32(rotationDegrees))
        ) {
            fail(`${label}[${index}].rotationDegrees must be a finite number or null`, options);
        }
        const sourceImage = item.sourceImage;
        if (
            sourceImage !== undefined &&
            (!isRecord(sourceImage) ||
                !Number.isSafeInteger(sourceImage.objectNumber) ||
                Number(sourceImage.objectNumber) <= 0 ||
                !Number.isSafeInteger(sourceImage.generationNumber) ||
                Number(sourceImage.generationNumber) < 0 ||
                !Number.isSafeInteger(sourceImage.byteLength) ||
                Number(sourceImage.byteLength) <= 0 ||
                typeof sourceImage.sha256 !== 'string' ||
                !/^[0-9a-f]{64}$/u.test(sourceImage.sha256) ||
                annotationId != null ||
                stableKey === undefined)
        ) {
            fail(`${label}[${index}].sourceImage must identify an unbound image recovery source`, options);
        }
        return {
            pageIndex: requirePageIndex(pageIndex),
            ...(item.author === undefined ? {} : { author: normalizeOptionalString(item.author, `${label}[${index}].author`, options) }),
            ...(sourceImage === undefined
                ? {}
                : {
                      sourceImage: {
                          objectNumber: Number(sourceImage.objectNumber),
                          generationNumber: Number(sourceImage.generationNumber),
                          byteLength: Number(sourceImage.byteLength),
                          sha256: String(sourceImage.sha256),
                      },
                  }),
            ...(stableKey === undefined ? {} : { stableKey: stableKey.trim() }),
            ...(annotationId === undefined ? {} : { annotationId }),
            x,
            y,
            width,
            height,
            ...(rotationDegrees === undefined ? {} : { rotationDegrees }),
        };
    });
}

function normalizePositiveInteger(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (typeof value !== 'number' || !Number.isInteger(value) || value < 1) {
        fail(`${label} must be a positive integer`, options);
    }
    return value;
}

function normalizeFiniteUnitNumber(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (typeof value !== 'number' || !isNativeF32(value) || value < 0 || value > 1) {
        fail(`${label} must be a finite number from 0 to 1`, options);
    }
    return value;
}

function normalizeFiniteNonNegativeNumber(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (typeof value !== 'number' || !isNativeF32(value) || value < 0) {
        fail(`${label} must be a finite non-negative number`, options);
    }
    return value;
}

function normalizePdfObjectGeneration(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0 || value > MAX_PDF_OBJECT_GENERATION) {
        fail(`${label} must be an integer from 0 to ${MAX_PDF_OBJECT_GENERATION}`, options);
    }
    return value;
}

function normalizeOptionalFiniteUnitNumber(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined || value === null) {
        return null;
    }
    return normalizeFiniteUnitNumber(value, label, options);
}

function normalizeNativeShapeOptionalString(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    const normalized = normalizeOptionalString(value, label, options);
    if (normalized !== null && normalized.length > PDF_NATIVE_MUTATION_LIMITS.shapeTextLength) {
        fail(`${label} is too long`, options);
    }
    return normalized;
}

function normalizeNativeMarkerRect(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeFreeTextNoteMarkerRect {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const left = normalizeFiniteUnitNumber(value.left, `${label}.left`, options);
    const top = normalizeFiniteUnitNumber(value.top, `${label}.top`, options);
    const width = normalizeFiniteUnitNumber(value.width, `${label}.width`, options);
    const height = normalizeFiniteUnitNumber(value.height, `${label}.height`, options);
    if (
        !isPdfNativeNormalizedRectInsidePageBounds({
            left,
            top,
            width,
            height,
        })
    ) {
        fail(`${label} must fit inside the normalized page bounds`, options);
    }
    return {
        left,
        top,
        width,
        height,
    };
}

function normalizeMarkupGeometry(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeMarkupMarkerRect[] | null {
    if (value === undefined || value === null) {
        return null;
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.markupGeometryItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.markupGeometryItems} rectangles`, options);
    }
    return Array.from(value, (rect, index) => normalizeNativeMarkerRect(rect, `${label}[${index}]`, options));
}

function validateMarkupGeometryBudget(count: number, label: string, options: IPdfNativeValidationOptions) {
    if (count > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must contain at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} rectangles in total`, options);
    }
}

function normalizeFreeTextNotes(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} notes`, options);
    }

    return Array.from(value, (note, index): IPdfNativeFreeTextNote => {
        if (!isRecord(note)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        if (typeof note.pageIndex !== 'number' || !Number.isSafeInteger(note.pageIndex) || note.pageIndex < 0) {
            fail(`${label}[${index}].pageIndex must be a non-negative safe integer`, options);
        }
        const stableKey =
            normalizeOptionalString(
                note.stableKey,
                `${label}[${index}].stableKey`,
                options,
                PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
            )?.trim() ?? '';
        if (!stableKey) {
            fail(`${label}[${index}].stableKey must be a non-empty string`, options);
        }
        if (typeof note.text !== 'string') {
            fail(`${label}[${index}].text must be a string`, options);
        }
        if (note.text.length > PDF_NATIVE_MUTATION_LIMITS.noteTextLength) {
            fail(`${label}[${index}].text must contain at most ${PDF_NATIVE_MUTATION_LIMITS.noteTextLength} characters`, options);
        }
        if (
            note.recoveryData !== undefined &&
            (typeof note.recoveryData !== 'string' ||
                note.recoveryData.length > 2 * 1024 * 1024 ||
                note.recoveryData.length % 2 !== 0 ||
                !/^[0-9a-f]+$/u.test(note.recoveryData))
        ) {
            fail(`${label}[${index}].recoveryData must be a bounded native recovery graph`, options);
        }
        return {
            pageIndex: requirePageIndex(note.pageIndex),
            stableKey,
            ...(note.recoveryData === undefined ? {} : { recoveryData: note.recoveryData }),
            text: note.text,
            markerRect: normalizeNativeMarkerRect(note.markerRect, `${label}[${index}].markerRect`, options),
            author: normalizeOptionalString(note.author, `${label}[${index}].author`, options),
            color: normalizeOptionalString(note.color, `${label}[${index}].color`, options),
            createdAt: normalizeOptionalTimestamp(note.createdAt, `${label}[${index}].createdAt`, options),
            ...(note.open === undefined
                ? {}
                : (() => {
                      if (typeof note.open !== 'boolean') {
                          fail(`${label}[${index}].open must be a boolean`, options);
                      }
                      return { open: note.open };
                  })()),
        };
    });
}

function normalizeAnnotationDeletes(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} deletes`, options);
    }

    return Array.from(value, (item, index): IPdfNativeAnnotationDelete => {
        if (!isRecord(item)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const stableKey = typeof item.stableKey === 'string' ? item.stableKey.trim() : '';
        const hasRef = item.objectNumber !== undefined || item.generationNumber !== undefined;
        const hasValidRef =
            typeof item.objectNumber === 'number' &&
            Number.isSafeInteger(item.objectNumber) &&
            item.objectNumber >= 1 &&
            typeof item.generationNumber === 'number' &&
            Number.isSafeInteger(item.generationNumber) &&
            item.generationNumber >= 0 &&
            item.generationNumber <= MAX_PDF_OBJECT_GENERATION;
        const createdAt = item.createdAt ?? null;
        if (
            typeof item.pageIndex !== 'number' ||
            !Number.isSafeInteger(item.pageIndex) ||
            item.pageIndex < 0 ||
            (hasRef && !hasValidRef) ||
            (!hasValidRef && !stableKey) ||
            (createdAt !== null && (typeof createdAt !== 'number' || !Number.isFinite(createdAt) || createdAt < 0))
        ) {
            fail(`${label}[${index}] must contain a valid pageIndex and either a PDF object ref or stableKey`, options);
        }
        const normalizedDelete = {
            pageIndex: requirePageIndex(item.pageIndex),
            ...(stableKey ? { stableKey } : {}),
            ...(createdAt !== null ? { createdAt: requireEpochMs(Math.trunc(createdAt)) } : {}),
        };
        if (!hasValidRef) {
            return normalizedDelete;
        }
        return {
            ...normalizedDelete,
            objectNumber: normalizePositiveInteger(item.objectNumber, `${label}[${index}].objectNumber`, options),
            generationNumber: normalizePdfObjectGeneration(item.generationNumber, `${label}[${index}].generationNumber`, options),
        };
    });
}

function normalizeOptionalPdfNativeNoteTextUpdates(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined) {
        return [];
    }
    return normalizePdfNativeNoteTextUpdates(value, label, {
        ...options,
        allowEmpty: true,
    });
}

function normalizePdfNativeNoteGeometryUpdates(
    value: unknown,
    label: string,
    options: IPdfNativeValidationOptions,
): IPdfNoteGeometryUpdate[] {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} geometry updates`, options);
    }

    return Array.from(value, (update, index): IPdfNoteGeometryUpdate => {
        if (!isRecord(update)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const objectNumber = update.objectNumber;
        const pageIndex = update.pageIndex;
        if (typeof objectNumber !== 'number' || !Number.isSafeInteger(objectNumber) || objectNumber < 1) {
            fail(`${label}[${index}].objectNumber must be a positive safe integer`, options);
        }
        const generationNumber = normalizePdfObjectGeneration(update.generationNumber, `${label}[${index}].generationNumber`, options);
        if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
            fail(`${label}[${index}].pageIndex must be a non-negative safe integer`, options);
        }
        return {
            objectNumber,
            generationNumber,
            pageIndex: requirePageIndex(pageIndex),
            markerRect: normalizeNativeMarkerRect(update.markerRect, `${label}[${index}].markerRect`, options),
            ...(update.color === undefined ? {} : { color: normalizeOptionalString(update.color, `${label}[${index}].color`, options) }),
            ...(update.open === undefined
                ? {}
                : (() => {
                      if (typeof update.open !== 'boolean') {
                          fail(`${label}[${index}].open must be a boolean`, options);
                      }
                      return { open: update.open };
                  })()),
        };
    });
}

function normalizeOpeningPageMutation(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeOpeningPageMutation {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const totalPages = value.totalPages;
    if (typeof totalPages !== 'number' || !Number.isSafeInteger(totalPages) || totalPages < 1) {
        fail(`${label}.totalPages must be a positive safe integer`, options);
    }
    const pageIndex = value.pageIndex;
    if (pageIndex !== null) {
        if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0 || pageIndex >= totalPages) {
            fail(`${label}.pageIndex must be null or a valid zero-based page index`, options);
        }
    }
    return {
        totalPages,
        pageIndex: pageIndex === null ? null : requirePageIndex(pageIndex),
    };
}

function normalizePageLabelRange(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativePageLabelRange {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const startPage = value.startPage;
    const style = value.style;
    const prefix = value.prefix;
    const startNumber = value.startNumber;
    if (typeof startPage !== 'number' || !Number.isSafeInteger(startPage) || startPage < 1) {
        fail(`${label}.startPage must be a positive safe integer`, options);
    }
    if (style !== null && !isOneOf(PDF_NATIVE_MUTATION_ENUM_VALUES.pageLabelStyles, style)) {
        fail(`${label}.style must be a valid PDF page-label style or null`, options);
    }
    if (typeof prefix !== 'string') {
        fail(`${label}.prefix must be a string`, options);
    }
    if (
        typeof startNumber !== 'number' ||
        !Number.isSafeInteger(startNumber) ||
        startNumber < 1 ||
        startNumber > PAGE_LABEL_MAX_NATIVE_START_NUMBER
    ) {
        fail(`${label}.startNumber must be a positive unsigned 32-bit integer`, options);
    }
    return {
        startPage,
        style,
        prefix,
        startNumber,
    };
}

function normalizePageLabelsMutation(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativePageLabelsMutation {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const totalPages = normalizePositiveInteger(value.totalPages, `${label}.totalPages`, options);
    if (!Array.isArray(value.ranges) || value.ranges.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label}.ranges must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} ranges`, options);
    }
    return {
        totalPages,
        ranges: Array.from(value.ranges, (range, index) => normalizePageLabelRange(range, `${label}.ranges[${index}]`, options)),
    };
}

function normalizeBookmarkColor(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined || value === null) {
        return null;
    }
    if (typeof value !== 'string' || !/^#[0-9a-f]{6}$/iu.test(value)) {
        fail(`${label} must be a #RRGGBB color string or null`, options);
    }
    return value.toLowerCase();
}

function normalizeBookmarkItems(
    value: unknown,
    label: string,
    state: IPdfNativeBookmarkState,
    options: IPdfNativeValidationOptions,
): IPdfBookmarkEntry[] {
    if (!Array.isArray(value)) {
        fail(`${label} must be an array`, options);
    }
    if (state.depth > PDF_NATIVE_MUTATION_LIMITS.bookmarkDepth) {
        fail(`${label} exceeds the maximum bookmark depth`, options);
    }
    return Array.from(value, (item, index): IPdfBookmarkEntry => {
        state.count += 1;
        if (state.count > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
            fail(`bookmark mutations must include at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} items`, options);
        }
        if (!isRecord(item)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const title = item.title;
        if (typeof title !== 'string') {
            fail(`${label}[${index}].title must be a string`, options);
        }
        const pageIndex = item.pageIndex;
        if (pageIndex !== null && (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0)) {
            fail(`${label}[${index}].pageIndex must be a non-negative safe integer or null`, options);
        }
        const namedDest = item.namedDest;
        if (namedDest !== null && typeof namedDest !== 'string') {
            fail(`${label}[${index}].namedDest must be a string or null`, options);
        }
        const pageYRatio = item.pageYRatio;
        if (
            pageYRatio !== undefined &&
            pageYRatio !== null &&
            (typeof pageYRatio !== 'number' || !isNativeF32(pageYRatio) || pageYRatio < 0 || pageYRatio > 1)
        ) {
            fail(`${label}[${index}].pageYRatio must be a finite number from 0 to 1 or null`, options);
        }
        const previousDepth = state.depth;
        state.depth = previousDepth + 1;
        let items: IPdfBookmarkEntry[];
        try {
            items = normalizeBookmarkItems(item.items, `${label}[${index}].items`, state, options);
        } finally {
            state.depth = previousDepth;
        }
        let sourceIntent: ReturnType<typeof decodeBookmarkSourceIntent>;
        try {
            sourceIntent = decodeBookmarkSourceIntent(item);
        } catch {
            fail(`${label}[${index}] has an invalid source destination, action or name`, options);
        }
        return {
            title,
            pageIndex: pageIndex === null ? null : requirePageIndex(pageIndex),
            pageYRatio: typeof pageYRatio === 'number' ? pageYRatio : null,
            ...sourceIntent,
            namedDest: namedDest,
            bold: item.bold === true,
            italic: item.italic === true,
            color: normalizeBookmarkColor(item.color, `${label}[${index}].color`, options),
            items,
        };
    });
}

function normalizeBookmarksMutation(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeBookmarksMutation {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    return {
        totalPages: normalizePositiveInteger(value.totalPages, `${label}.totalPages`, options),
        untitledLabel: typeof value.untitledLabel === 'string' ? value.untitledLabel : '',
        items: normalizeBookmarkItems(
            value.items,
            `${label}.items`,
            {
                count: 0,
                depth: 0,
            },
            options,
        ),
    };
}

function normalizeShapePoint(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeShapePoint {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    return {
        x: normalizeFiniteUnitNumber(value.x, `${label}.x`, options),
        y: normalizeFiniteUnitNumber(value.y, `${label}.y`, options),
    };
}

function normalizeShapePoints(
    value: unknown,
    label: string,
    state: IPdfNativeShapePointState,
    options: IPdfNativeValidationOptions,
    shapeState: IPdfNativeShapePointState,
) {
    if (value === undefined) {
        return undefined;
    }
    if (!Array.isArray(value)) {
        fail(`${label} must be an array`, options);
    }
    if (value.length > PDF_NATIVE_MUTATION_LIMITS.shapePoints) {
        fail(`${label} must include at most ${PDF_NATIVE_MUTATION_LIMITS.shapePoints} points`, options);
    }
    shapeState.count += value.length;
    if (shapeState.count > PDF_NATIVE_MUTATION_LIMITS.shapePoints) {
        fail(`${label} must contain at most ${PDF_NATIVE_MUTATION_LIMITS.shapePoints} points per shape`, options);
    }
    state.count += value.length;
    if (state.count > PDF_NATIVE_MUTATION_LIMITS.shapeSetPoints) {
        fail(`shape mutations must include at most ${PDF_NATIVE_MUTATION_LIMITS.shapeSetPoints} points`, options);
    }
    return Array.from(value, (point, index) => normalizeShapePoint(point, `${label}[${index}]`, options));
}

function normalizeShapeStrokes(
    value: unknown,
    label: string,
    state: IPdfNativeShapeSetState,
    options: IPdfNativeValidationOptions,
    shapeState: IPdfNativeShapePointState,
) {
    if (value === undefined) {
        return undefined;
    }
    if (!Array.isArray(value)) {
        fail(`${label} must be an array`, options);
    }
    if (value.length > PDF_NATIVE_MUTATION_LIMITS.shapeStrokes) {
        fail(`${label} must contain at most ${PDF_NATIVE_MUTATION_LIMITS.shapeStrokes} strokes`, options);
    }
    state.strokeCount += value.length;
    if (state.strokeCount > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`shape mutations must include at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} strokes`, options);
    }
    return Array.from(value, (points, index) => normalizeShapePoints(points, `${label}[${index}]`, state, options, shapeState) ?? []);
}

function normalizeShapeEnum<T extends string>(
    value: unknown,
    label: string,
    allowed: readonly T[],
    options: IPdfNativeValidationOptions,
): T;
function normalizeShapeEnum<T extends string>(
    value: unknown,
    label: string,
    allowed: readonly T[],
    options: IPdfNativeValidationOptions & { optional: true },
): T | null;
function normalizeShapeEnum<T extends string>(
    value: unknown,
    label: string,
    allowed: readonly T[],
    options: IPdfNativeValidationOptions & { optional?: boolean },
): T | null {
    if (value === undefined || value === null) {
        if (options.optional) {
            return null;
        }
        fail(`${label} is required`, options);
    }
    if (!isOneOf(allowed, value)) {
        fail(`${label} is not a supported value`, options);
    }
    return value;
}

function normalizeShapeAnnotation(
    value: unknown,
    label: string,
    state: IPdfNativeShapeSetState,
    options: IPdfNativeValidationOptions,
): IPdfNativeShapeAnnotation {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const type = normalizeShapeEnum(value.type, `${label}.type`, PDF_NATIVE_MUTATION_ENUM_VALUES.shapeTypes, options);
    const pageIndex = value.pageIndex;
    if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
        fail(`${label}.pageIndex must be a non-negative safe integer`, options);
    }
    const color = value.color;
    if (typeof color !== 'string' || color.length > PDF_NATIVE_MUTATION_LIMITS.shapeTextLength) {
        fail(`${label}.color must be a color string`, options);
    }
    const opacity = value.opacity;
    if (typeof opacity !== 'number' || !isNativeF32(opacity) || opacity < 0 || opacity > 1) {
        fail(`${label}.opacity must be a finite number from 0 to 1`, options);
    }
    const id = normalizeOptionalString(value.id, `${label}.id`, options, PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes);
    const shapeState = { count: 0 };
    const points = normalizeShapePoints(value.points, `${label}.points`, state, options, shapeState);
    const strokes = normalizeShapeStrokes(value.strokes, `${label}.strokes`, state, options, shapeState);
    const shape: IPdfNativeShapeAnnotation = {
        type,
        ...(value.author === undefined ? {} : { author: normalizeOptionalString(value.author, `${label}.author`, options) }),
        pageIndex: requirePageIndex(pageIndex),
        x: normalizeFiniteUnitNumber(value.x, `${label}.x`, options),
        y: normalizeFiniteUnitNumber(value.y, `${label}.y`, options),
        width: normalizeFiniteNonNegativeNumber(value.width, `${label}.width`, options),
        height: normalizeFiniteNonNegativeNumber(value.height, `${label}.height`, options),
        x2: normalizeOptionalFiniteUnitNumber(value.x2, `${label}.x2`, options),
        y2: normalizeOptionalFiniteUnitNumber(value.y2, `${label}.y2`, options),
        color,
        fillColor: normalizeNativeShapeOptionalString(value.fillColor, `${label}.fillColor`, options),
        opacity,
        strokeWidth: normalizeFiniteNonNegativeNumber(value.strokeWidth, `${label}.strokeWidth`, options),
        annotationId: normalizeOptionalString(
            value.annotationId,
            `${label}.annotationId`,
            options,
            PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
        ),
        stableKey: normalizeOptionalString(
            value.stableKey,
            `${label}.stableKey`,
            options,
            PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
        ),
        pdfSubtype: normalizeShapeEnum(value.pdfSubtype, `${label}.pdfSubtype`, PDF_NATIVE_MUTATION_ENUM_VALUES.shapePdfSubtypes, {
            ...options,
            optional: true,
        }),
        lineStartStyle: normalizeShapeEnum(
            value.lineStartStyle,
            `${label}.lineStartStyle`,
            PDF_NATIVE_MUTATION_ENUM_VALUES.shapeLineEndStyles,
            {
                ...options,
                optional: true,
            },
        ),
        lineEndStyle: normalizeShapeEnum(value.lineEndStyle, `${label}.lineEndStyle`, PDF_NATIVE_MUTATION_ENUM_VALUES.shapeLineEndStyles, {
            ...options,
            optional: true,
        }),
        createdAt: normalizeOptionalTimestamp(value.createdAt, `${label}.createdAt`, options),
        modifiedAt: normalizeOptionalTimestamp(value.modifiedAt, `${label}.modifiedAt`, options),
    };
    if (id !== null) {
        shape.id = id;
    }
    if (points !== undefined) {
        shape.points = points;
    }
    if (strokes !== undefined) {
        shape.strokes = strokes;
    }
    return shape;
}

function normalizeStringArray(
    value: unknown,
    label: string,
    maxItems: number,
    maxTextLength: number,
    options: IPdfNativeValidationOptions,
) {
    if (!Array.isArray(value) || value.length > maxItems) {
        fail(`${label} must be an array with at most ${maxItems} items`, options);
    }
    return Array.from(value, (item, index) => {
        if (typeof item !== 'string' || new TextEncoder().encode(item).byteLength > maxTextLength) {
            fail(`${label}[${index}] must be a string with at most ${maxTextLength} UTF-8 bytes`, options);
        }
        return item.trim();
    }).filter((item) => item.length > 0);
}

function normalizeMarkupSubtype(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (!isOneOf(PDF_NATIVE_MUTATION_ENUM_VALUES.markupSubtypes, value)) {
        fail(`${label} must be a supported text-markup subtype`, options);
    }
    return value;
}

function normalizeMarkupOptionalString(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    return normalizeOptionalString(value, label, options, PDF_NATIVE_MUTATION_LIMITS.markupTextLength);
}

function normalizeMarkupOptionalIndex(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined || value === null) {
        return null;
    }
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) {
        fail(`${label} must be a non-negative safe integer or null`, options);
    }
    return value;
}
export { normalizePdfNativeAnnotationIdentityBindings } from '@contracts/nativePdfIdentityBindings';

function normalizeMarkupHint(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeMarkupSubtypeHint {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const pageIndex = value.pageIndex;
    if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
        fail(`${label}.pageIndex must be a non-negative safe integer`, options);
    }
    const appAnnotationId = normalizeOptionalString(
        value.appAnnotationId,
        `${label}.appAnnotationId`,
        options,
        PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
    );
    const canonicalAppAnnotationId = appAnnotationId?.trim() ?? null;
    if (canonicalAppAnnotationId !== null && canonicalAppAnnotationId.length === 0) {
        fail(`${label}.appAnnotationId must be a non-empty string or null`, options);
    }
    const normalized = {
        subtype: normalizeMarkupSubtype(value.subtype, `${label}.subtype`, options),
        pageIndex: requirePageIndex(pageIndex),
        markerRect: normalizeNativeMarkerRect(value.markerRect, `${label}.markerRect`, options),
        markupGeometry: normalizeMarkupGeometry(value.markupGeometry, `${label}.markupGeometry`, options),
        ...(value.appAnnotationId === undefined ? {} : { appAnnotationId: canonicalAppAnnotationId }),
        annotationId: normalizeOptionalString(
            value.annotationId,
            `${label}.annotationId`,
            options,
            PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
        ),
        ...(value.author === undefined ? {} : { author: normalizeMarkupOptionalString(value.author, `${label}.author`, options) }),
        color: normalizeMarkupOptionalString(value.color, `${label}.color`, options),
        ...(value.contents === undefined
            ? {}
            : {
                  contents: normalizeOptionalString(
                      value.contents,
                      `${label}.contents`,
                      options,
                      3 * PDF_NATIVE_MUTATION_LIMITS.noteTextLength,
                  ),
              }),
        ...(value.createdAt === undefined ? {} : { createdAt: normalizeOptionalTimestamp(value.createdAt, `${label}.createdAt`, options) }),
        ...(value.modifiedAt === undefined
            ? {}
            : { modifiedAt: normalizeOptionalTimestamp(value.modifiedAt, `${label}.modifiedAt`, options) }),
        id: normalizeOptionalString(value.id, `${label}.id`, options, PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes),
        pageMarkupIndex: normalizeMarkupOptionalIndex(value.pageMarkupIndex, `${label}.pageMarkupIndex`, options),
        source: normalizeMarkupOptionalString(value.source, `${label}.source`, options),
    };
    if (value.opacity === undefined) {
        return normalized;
    }
    return {
        ...normalized,
        opacity: normalizeOptionalFiniteUnitNumber(value.opacity, `${label}.opacity`, options),
    };
}

function normalizeMarkupMutation(
    value: unknown,
    label: string,
    options: IPdfNativeValidationOptions,
): NonNullable<IPdfNativeMutationSet['markup']> {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    if (!Array.isArray(value.hints) || value.hints.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label}.hints must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} items`, options);
    }
    let geometryCount = 0;
    const hints = Array.from(value.hints, (hint, index) => {
        const normalized = normalizeMarkupHint(hint, `${label}.hints[${index}]`, options);
        geometryCount += normalized.markupGeometry?.length ?? 0;
        validateMarkupGeometryBudget(geometryCount, `${label}.hints`, options);
        return normalized;
    });
    if (hints.length === 0) {
        fail(`${label} must include at least one text-markup rewrite`, options);
    }
    return { hints };
}

function normalizePlacedImageSource(
    value: unknown,
    label: string,
    options: IPdfNativeValidationOptions,
): {
    source: IManagedTempFileHandle;
    byteLength: number;
} {
    const parsed = v.safeParse(MANAGED_TEMP_FILE_HANDLE_SCHEMA, value, { abortEarly: true });
    if (!parsed.success) {
        fail(`${label} must be a valid managed binary handle`, options);
    }

    const source = parsed.output;
    if (source.size === 0 || source.size > PDF_NATIVE_MUTATION_LIMITS.placedImageBytes) {
        fail(`${label} must reference bounded non-empty image bytes`, options);
    }

    return {
        source,
        byteLength: source.size,
    };
}

function normalizePlacedImage(
    value: unknown,
    label: string,
    byteState: IPdfNativePlacedImageByteState,
    options: IPdfNativeValidationOptions,
): SetRequired<IPdfNativePlacedImage, 'rotationDegrees'> {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const pageIndex = value.pageIndex;
    if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
        fail(`${label}.pageIndex must be a non-negative safe integer`, options);
    }
    const { x, y, width, height } = normalizePlacedImageBox(value, label, options);
    const rotationDegrees = value.rotationDegrees ?? null;
    if (rotationDegrees !== null && (typeof rotationDegrees !== 'number' || !isNativeF32(rotationDegrees))) {
        fail(`${label}.rotationDegrees must be a finite number or null`, options);
    }
    if (value.mimeType !== 'image/jpeg' && value.mimeType !== 'image/png') {
        fail(`${label}.mimeType must be image/jpeg or image/png`, options);
    }
    const stableKey =
        value.stableKey === undefined
            ? undefined
            : normalizeOptionalString(value.stableKey, `${label}.stableKey`, options, PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes);
    if (value.stableKey !== undefined && (stableKey === undefined || stableKey === null || stableKey.trim().length === 0)) {
        fail(`${label}.stableKey must be a non-empty string`, options);
    }
    const normalizedStableKey = stableKey === null ? undefined : stableKey?.trim();
    const annotationId = normalizeOptionalString(
        value.annotationId,
        `${label}.annotationId`,
        options,
        PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
    );
    const normalized: SetRequired<IPdfNativePlacedImage, 'rotationDegrees'> = {
        ...(value.author === undefined ? {} : { author: normalizeOptionalString(value.author, `${label}.author`, options) }),
        pageIndex: requirePageIndex(pageIndex),
        ...(normalizedStableKey === undefined ? {} : { stableKey: normalizedStableKey }),
        ...(value.annotationId === undefined ? {} : { annotationId }),
        x,
        y,
        width,
        height,
        rotationDegrees,
        mimeType: value.mimeType,
    };

    if (value.bytesBase64 !== undefined) {
        const { bytesBase64, byteLength, sha256 } = value;
        if (
            value.source !== undefined ||
            typeof byteLength !== 'number' ||
            !Number.isSafeInteger(byteLength) ||
            byteLength <= 0 ||
            byteLength > PDF_NATIVE_MUTATION_LIMITS.placedImageBytes ||
            typeof bytesBase64 !== 'string' ||
            bytesBase64.length !== Math.ceil(byteLength / 3) * 4 ||
            !/^[A-Za-z0-9+/]*={0,2}$/.test(bytesBase64) ||
            (bytesBase64.length / 4) * 3 - (bytesBase64.endsWith('==') ? 2 : bytesBase64.endsWith('=') ? 1 : 0) !== byteLength ||
            typeof sha256 !== 'string' ||
            !/^[a-fA-F0-9]{64}$/.test(sha256)
        ) {
            fail(`${label} must contain exactly one bounded image source with its length and SHA-256`, options);
        }
        byteState.totalBytes += byteLength;
        if (byteState.totalBytes > PDF_NATIVE_MUTATION_LIMITS.placedImagesTotalBytes) {
            fail(`placed image bytes must total at most ${PDF_NATIVE_MUTATION_LIMITS.placedImagesTotalBytes} bytes`, options);
        }
        return {
            ...normalized,
            bytesBase64,
            byteLength,
            sha256: sha256.toLowerCase(),
        };
    }
    const imageSource = normalizePlacedImageSource(value.source, `${label}.source`, options);
    byteState.totalBytes += imageSource.byteLength;
    if (byteState.totalBytes > PDF_NATIVE_MUTATION_LIMITS.placedImagesTotalBytes) {
        fail(`placed image bytes must total at most ${PDF_NATIVE_MUTATION_LIMITS.placedImagesTotalBytes} bytes`, options);
    }
    return {
        ...normalized,
        source: imageSource.source,
    };
}

function normalizePlacedImages(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} images`, options);
    }
    const byteState = { totalBytes: 0 };
    return Array.from(value, (image, index) => normalizePlacedImage(image, `${label}[${index}]`, byteState, options));
}

function normalizeShapesMutation(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativeShapesMutation {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    if (!Array.isArray(value.shapes) || value.shapes.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label}.shapes must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} shapes`, options);
    }
    const pointState: IPdfNativeShapeSetState = {
        count: 0,
        strokeCount: 0,
    };
    return {
        totalPages: normalizePositiveInteger(value.totalPages, `${label}.totalPages`, options),
        rewriteShapeState: value.rewriteShapeState === true,
        shapes: Array.from(value.shapes, (shape, index) =>
            normalizeShapeAnnotation(shape, `${label}.shapes[${index}]`, pointState, options),
        ),
        deletedAnnotationIds: normalizeStringArray(
            value.deletedAnnotationIds,
            `${label}.deletedAnnotationIds`,
            PDF_NATIVE_MUTATION_LIMITS.collectionItems,
            PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
            options,
        ),
        deletedStableKeys: normalizeStringArray(
            value.deletedStableKeys,
            `${label}.deletedStableKeys`,
            PDF_NATIVE_MUTATION_LIMITS.collectionItems,
            PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes,
            options,
        ),
    };
}

export function normalizePdfNativeModifiedAt(value: unknown, label: string, options: IPdfNativeValidationOptions = {}) {
    const normalized = typeof value === 'string' ? value.trim() : '';
    if (!isPdfDateString(normalized)) {
        fail(`${label} must be a PDF date string`, options);
    }
    return normalized;
}

export function normalizePdfNativeNoteTextUpdates(
    value: unknown,
    label: string,
    options: IPdfNativeNoteTextUpdateValidationOptions = {},
): IPdfNoteTextUpdate[] {
    if (!Array.isArray(value) || (!options.allowEmpty && value.length === 0) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        const emptyDescription = options.allowEmpty ? 'an array' : 'a non-empty array';
        fail(`${label} must be ${emptyDescription} with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} updates`, options);
    }

    return Array.from(value, (update, index): IPdfNoteTextUpdate => {
        if (!isRecord(update)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const objectNumber = update.objectNumber;
        const text = update.text;
        if (typeof objectNumber !== 'number' || !Number.isSafeInteger(objectNumber) || objectNumber < 1) {
            fail(`${label}[${index}].objectNumber must be a positive safe integer`, options);
        }
        const generationNumber = normalizePdfObjectGeneration(update.generationNumber, `${label}[${index}].generationNumber`, options);
        if (typeof text !== 'string') {
            fail(`${label}[${index}].text must be a string`, options);
        }
        if (text.length > PDF_NATIVE_MUTATION_LIMITS.noteTextLength) {
            fail(`${label}[${index}].text must contain at most ${PDF_NATIVE_MUTATION_LIMITS.noteTextLength} characters`, options);
        }
        return {
            objectNumber,
            generationNumber,
            text,
        };
    });
}

function normalizePageRotations(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativePageRotationMutation[] {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} rotations`, options);
    }
    const seen = new Set<number>();
    return value.map((item, index) => {
        if (!isRecord(item)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const pageIndex = item.pageIndex;
        if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
            fail(`${label}[${index}].pageIndex must be a non-negative safe integer`, options);
        }
        if (seen.has(pageIndex)) {
            fail(`${label}[${index}].pageIndex duplicates page index ${pageIndex}`, options);
        }
        seen.add(pageIndex);
        const angle = item.angle;
        if (angle !== 90 && angle !== 180 && angle !== 270) {
            fail(`${label}[${index}].angle must be 90, 180, or 270`, options);
        }
        return {
            pageIndex: requirePageIndex(pageIndex),
            angle,
        };
    });
}

function normalizePageCrops(value: unknown, label: string, options: IPdfNativeValidationOptions): IPdfNativePageCropMutation[] {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} crops`, options);
    }
    const seen = new Set<number>();
    return value.map((item, index) => {
        if (!isRecord(item)) {
            fail(`${label}[${index}] must be an object`, options);
        }
        const pageIndex = item.pageIndex;
        if (typeof pageIndex !== 'number' || !Number.isSafeInteger(pageIndex) || pageIndex < 0) {
            fail(`${label}[${index}].pageIndex must be a non-negative safe integer`, options);
        }
        if (seen.has(pageIndex)) {
            fail(`${label}[${index}].pageIndex duplicates page index ${pageIndex}`, options);
        }
        seen.add(pageIndex);
        const top = normalizeFiniteNonNegativeNumber(item.top, `${label}[${index}].top`, options);
        const bottom = normalizeFiniteNonNegativeNumber(item.bottom, `${label}[${index}].bottom`, options);
        const left = normalizeFiniteNonNegativeNumber(item.left, `${label}[${index}].left`, options);
        const right = normalizeFiniteNonNegativeNumber(item.right, `${label}[${index}].right`, options);
        if (item.physical !== undefined && typeof item.physical !== 'boolean') {
            fail(`${label}[${index}].physical must be a boolean`, options);
        }
        return {
            pageIndex: requirePageIndex(pageIndex),
            top,
            bottom,
            left,
            right,
            ...(item.physical === true ? { physical: true } : {}),
        };
    });
}

function normalizePageCropRemovals(value: unknown, label: string, options: IPdfNativeValidationOptions) {
    if (value === undefined) {
        return [];
    }
    if (!Array.isArray(value) || value.length > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} must be an array with at most ${PDF_NATIVE_MUTATION_LIMITS.collectionItems} pages`, options);
    }
    const seen = new Set<number>();
    return value.map((item, index) => {
        if (typeof item !== 'number' || !Number.isSafeInteger(item) || item < 0) {
            fail(`${label}[${index}] must be a non-negative safe integer`, options);
        }
        if (seen.has(item)) {
            fail(`${label}[${index}] duplicates page index ${item}`, options);
        }
        seen.add(item);
        return requirePageIndex(item);
    });
}

const correctionWord = v.pipe(v.string(), v.minLength(1), v.maxLength(4096), v.regex(/^[^\s\p{Cc}\p{Cs}]+$/u));
const correctionSchema = v.strictObject({
    pageIndex: v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.transform(requirePageIndex)),
    words: v.pipe(
        v.array(
            v.strictObject({
                index: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
                before: correctionWord,
                after: correctionWord,
            }),
        ),
        v.minLength(1),
        v.maxLength(PDF_NATIVE_MUTATION_LIMITS.collectionItems),
    ),
});

export function normalizePdfNativeMutationSet(
    value: unknown,
    label: string,
    options: IPdfNativeValidationOptions = {},
): IPdfNativeMutationSet {
    if (!isRecord(value)) {
        fail(`${label} must be an object`, options);
    }
    const updates = normalizeOptionalPdfNativeNoteTextUpdates(value.updates, `${label}.updates`, options);
    const geometryUpdates = normalizePdfNativeNoteGeometryUpdates(value.geometryUpdates, `${label}.geometryUpdates`, options);
    const freeTextNotes = normalizeFreeTextNotes(value.freeTextNotes, `${label}.freeTextNotes`, options);
    if (value.textBoxes !== undefined && value.freeTextEditors !== undefined) {
        fail(`${label} must include only one of textBoxes or freeTextEditors`, options);
    }
    const textBoxes = normalizeTextBoxes(value.textBoxes ?? value.freeTextEditors, `${label}.textBoxes`, options);
    const deletes = normalizeAnnotationDeletes(value.deletes, `${label}.deletes`, options);
    const pageRotations = normalizePageRotations(value.pageRotations, `${label}.pageRotations`, options);
    const correction = v.safeParse(v.optional(correctionSchema), value.ocrCorrection, { abortEarly: true });
    if (!correction.success) {
        fail(`${label}.ocrCorrection must contain word substitutions on one page`, options);
    }
    const pageCrops = normalizePageCrops(value.pageCrops, `${label}.pageCrops`, options);
    const pageCropRemovals = normalizePageCropRemovals(value.pageCropRemovals, `${label}.pageCropRemovals`, options);
    if (pageCrops.length > 0 && pageCropRemovals.length > 0) {
        const croppedPages = new Set<number>(pageCrops.map((crop) => crop.pageIndex));
        for (const pageIndex of pageCropRemovals) {
            if (croppedPages.has(pageIndex)) {
                fail(`${label}.pageCropRemovals conflicts with ${label}.pageCrops for page index ${pageIndex}`, options);
            }
        }
    }
    const pageLabels =
        value.pageLabels === undefined ? null : normalizePageLabelsMutation(value.pageLabels, `${label}.pageLabels`, options);
    const bookmarks = value.bookmarks === undefined ? null : normalizeBookmarksMutation(value.bookmarks, `${label}.bookmarks`, options);
    const openingPage =
        value.openingPage === undefined ? null : normalizeOpeningPageMutation(value.openingPage, `${label}.openingPage`, options);
    const shapes = value.shapes === undefined ? null : normalizeShapesMutation(value.shapes, `${label}.shapes`, options);
    const markup = value.markup === undefined ? null : normalizeMarkupMutation(value.markup, `${label}.markup`, options);
    const placedImages = normalizePlacedImages(value.placedImages, `${label}.placedImages`, options);
    const placedImageGeometryUpdates = normalizePlacedImageGeometryUpdates(
        value.placedImageGeometryUpdates,
        `${label}.placedImageGeometryUpdates`,
        options,
    );
    if (
        updates.length +
            geometryUpdates.length +
            freeTextNotes.length +
            deletes.length +
            textBoxes.length +
            pageRotations.length +
            (correction.output?.words.length ?? 0) +
            pageCrops.length +
            pageCropRemovals.length ===
            0 &&
        !pageLabels &&
        !bookmarks &&
        !openingPage &&
        !shapes &&
        !markup &&
        placedImages.length === 0 &&
        placedImageGeometryUpdates.length === 0
    ) {
        fail(`${label} must include at least one native PDF mutation`, options);
    }
    const originalAppearanceSource =
        value.originalAppearanceSource === undefined ? undefined : parseDocumentRef(value.originalAppearanceSource);
    if (originalAppearanceSource === null) {
        fail(`${label}.originalAppearanceSource must be a document reference`, options);
    }
    const normalized: IPdfNativeMutationSet = {
        ...(originalAppearanceSource === undefined ? {} : { originalAppearanceSource }),
        ...(updates.length > 0 ? { updates } : {}),
        ...(geometryUpdates.length > 0 ? { geometryUpdates } : {}),
        ...(freeTextNotes.length > 0 ? { freeTextNotes } : {}),
        ...(textBoxes.length > 0 ? { textBoxes } : {}),
        ...(deletes.length > 0 ? { deletes } : {}),
        ...(pageRotations.length > 0 ? { pageRotations } : {}),
        ...(correction.output ? { ocrCorrection: correction.output } : {}),
        ...(pageCrops.length > 0 ? { pageCrops } : {}),
        ...(pageCropRemovals.length > 0 ? { pageCropRemovals } : {}),
        ...(pageLabels ? { pageLabels } : {}),
        ...(bookmarks ? { bookmarks } : {}),
        ...(openingPage ? { openingPage } : {}),
        ...(shapes ? { shapes } : {}),
        ...(markup ? { markup } : {}),
        ...(placedImages.length > 0 ? { placedImages } : {}),
        ...(placedImageGeometryUpdates.length > 0 ? { placedImageGeometryUpdates } : {}),
    };
    validateNativeMutationCollectionBudget(normalized, label, options);
    return normalized;
}

function countNativeBookmarkItems(items: readonly IPdfBookmarkEntry[]): number {
    return items.reduce((total, item) => total + 1 + countNativeBookmarkItems(item.items), 0);
}

function countNativeMutationItems(mutations: IPdfNativeMutationSet): number {
    let total = 0;
    const add = (count: number) => {
        total = Math.min(PDF_NATIVE_MUTATION_LIMITS.collectionItems + 1, total + count);
    };
    add(mutations.updates?.length ?? 0);
    add(mutations.geometryUpdates?.length ?? 0);
    add(mutations.freeTextNotes?.length ?? 0);
    if (mutations.textBoxes !== undefined && mutations.freeTextEditors !== undefined) {
        add(PDF_NATIVE_MUTATION_LIMITS.collectionItems + 1);
    }
    add((mutations.textBoxes ?? mutations.freeTextEditors)?.length ?? 0);
    add(mutations.deletes?.length ?? 0);
    add(mutations.pageRotations?.length ?? 0);
    add(mutations.ocrCorrection?.words.length ?? 0);
    add(mutations.pageCrops?.length ?? 0);
    add(mutations.pageCropRemovals?.length ?? 0);
    add(mutations.pageLabels?.ranges.length ?? 0);
    add(mutations.bookmarks ? countNativeBookmarkItems(mutations.bookmarks.items) : 0);
    if (mutations.openingPage) {
        add(1);
    }
    if (mutations.shapes) {
        add(mutations.shapes.shapes.length);
        add(mutations.shapes.deletedAnnotationIds.length);
        add(mutations.shapes.deletedStableKeys.length);
    }
    if (mutations.markup) {
        add(mutations.markup.hints.length);
        for (const hint of mutations.markup.hints) {
            add(hint.markupGeometry?.length ?? 0);
        }
    }
    add(mutations.placedImages?.length ?? 0);
    add(mutations.placedImageGeometryUpdates?.length ?? 0);
    return total;
}

function validateNativeMutationCollectionBudget(mutations: IPdfNativeMutationSet, label: string, options: IPdfNativeValidationOptions) {
    if (countNativeMutationItems(mutations) > PDF_NATIVE_MUTATION_LIMITS.collectionItems) {
        fail(`${label} exceed the ${PDF_NATIVE_MUTATION_LIMITS.collectionItems}-item aggregate admission ceiling`, options);
    }
}

export {
    PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS,
    PDF_NATIVE_TEXT_BOX_SOURCE_DESCRIPTOR_SCHEMA,
    normalizePdfNativeTextBoxAppearanceRequest,
    normalizePdfNativeTextBoxAppearanceMetadata,
} from '@contracts/nativePdfTextBoxAppearance';
export { PDF_NATIVE_MUTATION_LIMITS } from '@contracts/nativePdfMutationAdmission';
export type { IPdfNativeValidationOptions } from '@contracts/nativePdfMutationAdmission';
