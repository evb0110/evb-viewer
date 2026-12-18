/**
 * The platform-neutral provenance stamp verifier: schema, canonical JSON,
 * digests and hex transport decoding.
 */
import * as v from 'valibot';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { isRecord } from '@contracts/runtimeGuards';
import { SCAN_CLEANUP_OUTPUT_HALVES } from '@contracts/scan-cleanup/domain';
import type {
    INativeScanCleanupOptionsV3,
    IScanCleanupManualZones,
    IScanCleanupSourceCleanupGeometry,
    TScanCleanupLayoutMode,
    TScanCleanupOutputModeSetting,
    TScanCleanupPageAlignment,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupNormalizedRect, IScanCleanupNormalizedSplit } from '@contracts/scan-cleanup/geometry';
import { sha256Utf8Hex } from '@evb/scan-cleanup/core/sha256Utf8Hex';
import {
    SCAN_CLEANUP_ASSEMBLER_BACKENDS,
    SCAN_CLEANUP_TRANSPORT_MODES,
    type TScanCleanupAssemblerBackend,
} from '@evb/scan-cleanup/core/types';

export const SCAN_CLEANUP_STAMP_SCHEMA_VERSION_V1 = 1 as const;
export const SCAN_CLEANUP_STAMP_SCHEMA_ID_V1 = 'urn:evb:scan-cleanup:stamp:v1';
export const SCAN_CLEANUP_STAMP_SCHEMA_VERSION = 2 as const;
export const SCAN_CLEANUP_STAMP_SCHEMA_ID = 'urn:evb:scan-cleanup:stamp:v2';
export const SCAN_CLEANUP_CORE_BUILD_ID = 'evb-viewer-scan-cleanup-core-v1';
export const SCAN_CLEANUP_GIT_SHA_HEX_PATTERN = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/u;

export type TScanCleanupQualityPath = 'raster' | 'preserved-source';
type TTextToneDiagnostics = NonNullable<INativeScanCleanupOptionsV3['resolvedTextToneDiagnostics']>;

export interface IScanCleanupStampSourceCleanupGeometry {
    schemaVersion: number;
    rotationDegrees: TScanCleanupPageRotation;
    gridWidthPx: number;
    gridHeightPx: number;
    leafBoundaries: NonNullable<IScanCleanupSourceCleanupGeometry['leafBoundaries']> | null;
    ribbonCount: number;
    ownershipSha256: string;
}

export interface IScanCleanupStampEffectiveOptions {
    qualityPath: TScanCleanupQualityPath;
    preserveOriginalQuality: boolean;
    layoutMode: TScanCleanupLayoutMode;
    readingOrder: 'ltr' | 'rtl';
    dpi: number;
    sourceDpi: number;
    sourceHasBilevelLayer: boolean;
    sourceBackgroundDpi: number | null;
    requestedRenderDpi: number;
    renderCrop: IScanCleanupNormalizedRect | null;
    binarization: 'auto' | 'otsu' | 'sauvola' | 'wolf';
    thickness: number;
    normalizeIllumination: boolean;
    despeckle: boolean;
    despeckleLevel: 'off' | 'cautious' | 'normal' | 'aggressive';
    outputMode: TScanCleanupOutputModeSetting;
    explicitlyRequestedBw?: true;
    preferSoftAlphaForeground: boolean | null;
    resolvedTextToneDiagnostics: TTextToneDiagnostics | null;
    ocrMode: boolean;
    layout: INativeScanCleanupOptionsV3['layout'];
    manualSplit: IScanCleanupNormalizedSplit | null;
    automaticSplit: IScanCleanupNormalizedSplit | null;
    manualSkewDegrees: number | null;
    manualContentBoxes: NonNullable<INativeScanCleanupOptionsV3['manualContentBoxes']>;
    automaticSkewDegrees: NonNullable<INativeScanCleanupOptionsV3['automaticSkewDegrees']>;
    automaticContentBoxes: NonNullable<INativeScanCleanupOptionsV3['automaticContentBoxes']>;
    placementAnchors?: NonNullable<INativeScanCleanupOptionsV3['placementAnchors']>;
    sourceCleanupGeometry?: IScanCleanupStampSourceCleanupGeometry;
    manualZones: IScanCleanupManualZones;
    cropContent: boolean;
    matchPageSize: boolean;
    pageAlignment: TScanCleanupPageAlignment;
    placementOverrides: NonNullable<INativeScanCleanupOptionsV3['placementOverrides']>;
    margins: INativeScanCleanupOptionsV3['margins'];
    experimental: {
        autoDewarp: boolean;
        autoDewarpDepth: number | null;
    };
    rotationDegrees: TScanCleanupPageRotation;
    excluded: boolean;
    skipBlankPages: boolean;
    maxPixels: number;
    maxDimensionPx: number;
}

const sha256Schema = v.pipe(v.string(), v.regex(/^[0-9a-f]{64}$/u));
const sourcePageSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const buildIdsEntries = {
    coreBuildId: v.pipe(v.string(), v.minLength(1)),
    nativeBinarySha256s: v.record(v.string(), sha256Schema),
    assemblerBackend: v.picklist(SCAN_CLEANUP_ASSEMBLER_BACKENDS),
    transportMode: v.picklist(SCAN_CLEANUP_TRANSPORT_MODES),
};
const stampEntries = {
    sourceSha256: sha256Schema,
    resolvedPlanSha256: sha256Schema,
    effectiveOptions: v.strictObject({
        perSourcePage: v.pipe(
            v.array(
                v.strictObject({
                    sourcePage: sourcePageSchema,
                    // Covered by its page plan digest, which decoding recomputes.
                    options: v.custom<IScanCleanupStampEffectiveOptions>(isRecord),
                }),
            ),
            v.minLength(1),
        ),
    }),
    outputMappings: v.pipe(
        v.array(
            v.strictObject({
                sourcePage: sourcePageSchema,
                half: v.picklist(SCAN_CLEANUP_OUTPUT_HALVES),
                outputOrdinal: v.nullable(sourcePageSchema),
                rotationDegrees: v.picklist([0, 90, 180, 270] as const),
                excluded: v.boolean(),
                blank: v.boolean(),
            }),
        ),
        v.minLength(1),
    ),
    pagePlanDigests: v.array(
        v.strictObject({
            sourcePage: sourcePageSchema,
            planSha256: sha256Schema,
            evidenceSha256: sha256Schema,
        }),
    ),
};
const stampShapeSchema = v.variant('schemaVersion', [
    v.strictObject({
        ...stampEntries,
        schemaVersion: v.literal(SCAN_CLEANUP_STAMP_SCHEMA_VERSION_V1),
        buildIds: v.strictObject({
            ...buildIdsEntries,
            coreSchemaId: v.literal(SCAN_CLEANUP_STAMP_SCHEMA_ID_V1),
        }),
    }),
    v.strictObject({
        ...stampEntries,
        schemaVersion: v.literal(SCAN_CLEANUP_STAMP_SCHEMA_VERSION),
        buildIds: v.strictObject({
            ...buildIdsEntries,
            coreSchemaId: v.literal(SCAN_CLEANUP_STAMP_SCHEMA_ID),
            gitSha: v.pipe(v.string(), v.regex(SCAN_CLEANUP_GIT_SHA_HEX_PATTERN)),
        }),
    }),
]);

export type TScanCleanupProvenanceStamp = v.InferOutput<typeof stampShapeSchema>;
export type IScanCleanupProvenanceStamp = TScanCleanupProvenanceStamp;
export type TScanCleanupStampBuildIds = TScanCleanupProvenanceStamp['buildIds'];
type IScanCleanupStampBuildIdsV1 = Extract<TScanCleanupStampBuildIds, { coreSchemaId: typeof SCAN_CLEANUP_STAMP_SCHEMA_ID_V1 }>;
export type IScanCleanupStampEffectiveOptionsRecord = TScanCleanupProvenanceStamp['effectiveOptions']['perSourcePage'][number];
export type IScanCleanupStampPagePlanDigest = TScanCleanupProvenanceStamp['pagePlanDigests'][number];

export const SCAN_CLEANUP_PROVENANCE_STAMP_SCHEMA = v.pipe(
    stampShapeSchema,
    v.check((stamp) => {
        const optionsBySourcePage = new Map<number, IScanCleanupStampEffectiveOptionsRecord>();
        for (const item of stamp.effectiveOptions.perSourcePage) {
            if (!optionsBySourcePage.has(item.sourcePage)) {
                optionsBySourcePage.set(item.sourcePage, item);
            }
        }
        const planShaBySourcePage = new Map<number, string>();
        return stamp.pagePlanDigests.every((digest) => {
            const record = optionsBySourcePage.get(digest.sourcePage);
            if (record === undefined) {
                return false;
            }
            let planSha256 = planShaBySourcePage.get(digest.sourcePage);
            if (planSha256 === undefined) {
                planSha256 = sha256ScanCleanupJson(record.options);
                planShaBySourcePage.set(digest.sourcePage, planSha256);
            }
            return planSha256 === digest.planSha256;
        });
    }, 'pagePlanDigests do not match effective options'),
    v.check(
        (stamp) =>
            sha256ScanCleanupJson({
                sourceSha256: stamp.sourceSha256,
                effectiveOptions: stamp.effectiveOptions,
                outputMappings: stamp.outputMappings,
                pagePlanDigests: stamp.pagePlanDigests,
                buildIds: buildResolvedPlanBuildIds(stamp.buildIds),
            }) === stamp.resolvedPlanSha256,
        'resolved plan digest does not match the stamp payload',
    ),
);

export interface IScanCleanupStampVerification {
    status: 'valid' | 'unstamped' | 'invalid';
    reason?: string;
    payload?: TScanCleanupProvenanceStamp;
}

export interface IVerifyScanCleanupProvenanceStampOptions {
    expectedSourceSha256?: string;
    expectedCoreBuildId?: string;
    expectedAssemblerBackend?: TScanCleanupAssemblerBackend;
    expectedNativeBinarySha256s?: Record<string, string>;
}

export function canonicalScanCleanupJson(value: unknown): string {
    return JSON.stringify(sortJsonValue(value));
}

function sha256ScanCleanupJson(value: unknown): string {
    return sha256Utf8Hex(canonicalScanCleanupJson(value));
}

export function decodeScanCleanupProvenanceStampHex(hex: string): TScanCleanupProvenanceStamp {
    if (!/^[0-9a-f]+$/u.test(hex) || hex.length % 2 !== 0) {
        throw new Error('provenance stamp must be lowercase hexadecimal');
    }
    const bytes = new Uint8Array(hex.length / 2);
    for (let index = 0; index < bytes.length; index += 1) {
        bytes[index] = Number.parseInt(hex.slice(index * 2, index * 2 + 2), 16);
    }
    let json: string;
    try {
        json = new TextDecoder('utf-8', {
            fatal: true,
            ignoreBOM: true,
        }).decode(bytes);
    } catch {
        throw new Error('provenance stamp is not valid UTF-8');
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(json);
    } catch {
        throw new Error('provenance stamp is not valid JSON');
    }
    if (canonicalScanCleanupJson(parsed) !== json) {
        throw new Error('provenance stamp JSON is not canonical sorted-key JSON');
    }
    return v.parse(SCAN_CLEANUP_PROVENANCE_STAMP_SCHEMA, parsed, { abortEarly: true });
}

export function verifyScanCleanupProvenanceStampHex(
    hex: string | null | undefined,
    options: IVerifyScanCleanupProvenanceStampOptions = {},
): IScanCleanupStampVerification {
    if (hex === undefined || hex === null || hex === '') {
        return {
            status: 'unstamped',
            reason: 'missing provenance stamp',
        };
    }
    try {
        const payload = decodeScanCleanupProvenanceStampHex(hex);
        if (options.expectedSourceSha256 !== undefined && payload.sourceSha256 !== options.expectedSourceSha256) {
            throw new Error('source hash does not match the provenance stamp');
        }
        if (options.expectedCoreBuildId !== undefined && payload.buildIds.coreBuildId !== options.expectedCoreBuildId) {
            throw new Error('core build ID does not match the provenance stamp');
        }
        if (options.expectedAssemblerBackend !== undefined && payload.buildIds.assemblerBackend !== options.expectedAssemblerBackend) {
            throw new Error('assembler backend does not match the provenance stamp');
        }
        for (const [role, expected] of Object.entries(options.expectedNativeBinarySha256s ?? {})) {
            if (payload.buildIds.nativeBinarySha256s[role] !== expected) {
                throw new Error(`native binary hash does not match for ${role}`);
            }
        }
        return {
            status: 'valid',
            payload,
        };
    } catch (error) {
        return {
            status: 'invalid',
            reason: getErrorMessage(error),
        };
    }
}

function buildResolvedPlanBuildIds(buildIds: TScanCleanupStampBuildIds): IScanCleanupStampBuildIdsV1 {
    return {
        coreSchemaId: SCAN_CLEANUP_STAMP_SCHEMA_ID_V1,
        coreBuildId: buildIds.coreBuildId,
        nativeBinarySha256s: { ...buildIds.nativeBinarySha256s },
        assemblerBackend: buildIds.assemblerBackend,
        transportMode: buildIds.transportMode,
    };
}

function sortJsonValue(value: unknown): unknown {
    if (Array.isArray(value)) {
        return value.map(sortJsonValue);
    }
    if (isRecord(value)) {
        return Object.fromEntries(
            Object.keys(value)
                .sort()
                .map((key) => [key, sortJsonValue(value[key])]),
        );
    }
    if (value === undefined) {
        throw new Error('Cannot canonicalize undefined');
    }
    if (typeof value === 'number' && !Number.isFinite(value)) {
        throw new Error('Cannot canonicalize non-finite number');
    }
    return value;
}
