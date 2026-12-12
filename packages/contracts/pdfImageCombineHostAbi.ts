import type { HostBuildPdfResponse, HostConvertImageResponse, NetpbmProbe } from '@contracts/pdfImageCombineHostWire.generated';
import * as v from 'valibot';

/**
 * The host-I/O image combiner (`evb-pdf-image-combine-host.wasm`, `native/pdf-image-combine/src/wasm_host.rs`):
 * its `evb_host` imports, the statuses a host answers them with, and the admission desktop and the browser
 * both run it under.
 */
export const PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME = 'evb-pdf-image-combine-host.wasm';
export const PDF_IMAGE_COMBINE_HOST_ABI_VERSION = 1;

/** Every import the module may take, all from the `evb_host` module; a build with any other import is not this ABI. */
export const PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES = [
    'evb_host_input_close',
    'evb_host_input_len',
    'evb_host_input_open',
    'evb_host_input_read',
    'evb_host_last_error',
    'evb_host_progress',
    'evb_host_sink_write',
    'evb_host_sink_zero_fill',
] as const;

/** A host import's failure, which the engine maps to its error code with `evb_host_last_error` as the message. */
export const PDF_IMAGE_COMBINE_HOST_STATUS = {
    io: -1,
    tooLarge: -2,
    nativeFailure: -3,
    invalidRequest: -4,
    cancelled: -5,
} as const;

/** `evb_host_progress(processed, ...)` with this `processed` only asks whether the job was canceled. */
export const PDF_IMAGE_COMBINE_HOST_PROGRESS_POLL = 0xffff_ffff;

const MIB = 1024 * 1024;

/** Desktop's default admission for a combine; per input and per page, never for the whole job. */
export const PDF_IMAGE_COMBINE_HOST_DEFAULT_LIMITS = {
    /** Per input, checked at open and by the engine's whole-file readers. */
    maxInputBytes: 512 * MIB,
    maxImagePixels: 80_000_000,
    maxBilevelPixels: 160_000_000,
    maxTiffFrames: 250,
    maxOpenInputs: 32,
    maxInFlightBytes: 256 * MIB,
    // One oversized page is admitted alone up to this many bytes, after the in-flight pages drain. Above the
    // in-flight share but well inside the wasm32 address space, so one large page cannot exhaust a worker.
    maxExclusivePageBytes: 1_536 * MIB,
} as const;

const nonNegativeSafeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveDimension = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff));
const channelValue = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(255));
const ratio = v.pipe(v.number(), v.minValue(0), v.maxValue(1));

const hostBuildPdfResponseSchema = v.strictObject({
    pageCount: nonNegativeSafeInteger,
    processedSpecs: nonNegativeSafeInteger,
    bytesWritten: nonNegativeSafeInteger,
    peakOpenFds: nonNegativeSafeInteger,
    peakInFlightBytes: nonNegativeSafeInteger,
    exclusiveAdmissions: nonNegativeSafeInteger,
});

const hostConvertImageResponseSchema = v.strictObject({
    width: positiveDimension,
    height: positiveDimension,
    channels: v.pipe(
        v.number(),
        v.check((channels) => channels === 1 || channels === 3 || channels === 4),
    ),
    bytesWritten: nonNegativeSafeInteger,
});

const hostNetpbmProbeResponseSchema = v.strictObject({
    magic: v.pipe(v.string(), v.picklist(['P4', 'P5', 'P6'])),
    width: positiveDimension,
    height: positiveDimension,
    dataOffset: nonNegativeSafeInteger,
    nonWhiteRatio: ratio,
    darkRatio: ratio,
    colorRatio: ratio,
    maxDarkRunRatio: ratio,
    minChannel: channelValue,
    maxChannel: channelValue,
    blackRatio: ratio,
    maxBlackRunRatio: ratio,
    dominantColor: v.strictTuple([channelValue, channelValue, channelValue]),
});

type TAssertParity<T extends true> = T;
type TSameShape<A, B> = [A] extends [B] ? ([B] extends [A] ? true : false) : false;
export type THostBuildPdfResponseParity = TAssertParity<TSameShape<HostBuildPdfResponse, v.InferOutput<typeof hostBuildPdfResponseSchema>>>;
export type THostConvertImageResponseParity = TAssertParity<
    TSameShape<HostConvertImageResponse, v.InferOutput<typeof hostConvertImageResponseSchema>>
>;
// Rust stores the magic as String. The decoder also narrows it to the formats the probe reads.
export type THostNetpbmProbeResponseParity = TAssertParity<TSameShape<NetpbmProbe, v.InferInput<typeof hostNetpbmProbeResponseSchema>>>;

export function decodeHostBuildPdfResponse(receipt: unknown): HostBuildPdfResponse {
    return v.parse(hostBuildPdfResponseSchema, receipt);
}

export function decodeHostConvertImageResponse(receipt: unknown): HostConvertImageResponse {
    return v.parse(hostConvertImageResponseSchema, receipt);
}

export function decodeHostNetpbmProbeResponse(receipt: unknown): v.InferOutput<typeof hostNetpbmProbeResponseSchema> {
    return v.parse(hostNetpbmProbeResponseSchema, receipt);
}

export function parseHostBuildPdfResponseJson(json: string): HostBuildPdfResponse {
    return decodeHostBuildPdfResponse(JSON.parse(json));
}

export function parseHostConvertImageResponseJson(json: string): HostConvertImageResponse {
    return decodeHostConvertImageResponse(JSON.parse(json));
}

export function parseHostNetpbmProbeResponseJson(json: string): ReturnType<typeof decodeHostNetpbmProbeResponse> {
    return decodeHostNetpbmProbeResponse(JSON.parse(json));
}
