export const PDF_RENDER_TRACE_VERSION = 2 as const;

export interface IPdfNavLogEntry {
    message: string;
    args: unknown[];
    loggedAtMs: number;
}

export interface IPdfRenderTraceEntry {
    event: string;
    payload: Record<string, unknown>;
}

const opaqueBlobIds = new WeakMap<Blob, string>();
let nextOpaqueBlobSeq = 0;

function fnv1a32Hex(input: string, seed: number) {
    let hash = seed >>> 0;
    for (let index = 0; index < input.length; index += 1) {
        hash ^= input.charCodeAt(index);
        hash = Math.imul(hash, 0x01000193) >>> 0;
    }
    return hash.toString(16).padStart(8, '0');
}

/**
 * Produces an opaque deterministic identifier for a PDF open source so opt-in
 * diagnostics can correlate the same source across boundaries without exposing
 * file paths or document contents.
 */
export function createOpaqueTraceSourceId(source: string | Blob | { readonly path: string } | null | undefined): string | null {
    if (source === null || source === undefined) {
        return null;
    }
    if (typeof source !== 'string' && !('path' in source)) {
        const existing = opaqueBlobIds.get(source);
        if (existing) {
            return existing;
        }
        nextOpaqueBlobSeq += 1;
        const created = `blob:${nextOpaqueBlobSeq}:${source.size}`;
        opaqueBlobIds.set(source, created);
        return created;
    }
    const rawPath = typeof source === 'string' ? source : source.path;
    if (rawPath.length === 0) {
        return null;
    }
    const low = fnv1a32Hex(rawPath, 0x811c9dc5);
    const high = fnv1a32Hex(rawPath, 0x9e3779b9);
    return `path:${high}${low}`;
}
