import { createHash } from 'node:crypto';

/**
 * Synthetic document bytes. The store treats a document as opaque bytes at this layer, so these need only be distinct
 * and PDF-shaped; no real document, title or path is involved.
 */
export const PAYLOADS = {
    original: '%PDF-1.7\n% round-trip original\n%%EOF\n',
    edited: '%PDF-1.7\n% round-trip edit A, rewritten\n%%EOF\n',
    editedAgain: '%PDF-1.7\n% round-trip edit B, rewritten after A\n%%EOF\n',
    appendA: '\n% round-trip incremental update A\n%%EOF\n',
    appendB: '\n% round-trip incremental update B\n%%EOF\n',
    partialTail: '\n% round-trip incremental update cut sh',
} as const satisfies Readonly<Record<string, string>>;
export type TPayloadName = keyof typeof PAYLOADS;

export const bytesOf = (...names: readonly TPayloadName[]) => new TextEncoder().encode(names.map((name) => PAYLOADS[name]).join(''));

export const digestOf = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

export const payloadDigest = (...names: readonly TPayloadName[]) => digestOf(bytesOf(...names));

/** JSON with object keys sorted, so equal drafts digest equally whatever order a writer used. */
export function canonicalJson(value: unknown): string {
    if (Array.isArray(value)) {
        return `[${value.map(canonicalJson).join(',')}]`;
    }
    if (value !== null && typeof value === 'object') {
        const entries = Object.entries(value)
            .filter(([, item]) => item !== undefined)
            .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0));
        return `{${entries.map(([key, item]) => `${JSON.stringify(key)}:${canonicalJson(item)}`).join(',')}}`;
    }
    return JSON.stringify(value);
}

export const jsonDigest = (value: unknown) => digestOf(new TextEncoder().encode(canonicalJson(value)));

export const DRAFT = { entities: [{ kind: 'note', text: 'draft one' }] } as const;

/** Window records beside the good one: one names a document that is gone, one has a format neither app knows. */
export const STALE_RECORDS = {
    'webcontents-5': { version: 1, tabs: { gone: { directory: 'gone-document', view: null } }, layout: null },
    'webcontents-6': { version: 999, tabs: {}, layout: null },
} as const;
