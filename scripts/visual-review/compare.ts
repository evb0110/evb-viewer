import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import * as v from 'valibot';
import { sha256, type TCapture } from './capture';

const digest = v.pipe(v.string(), v.regex(/^[0-9a-f]{64}$/u));
// Only read the fields used for comparison. Never follow a filename from a previous manifest.
const baselineSchema = v.object({
    schemaVersion: v.literal(1),
    checkout: v.object({ revision: v.string(), dirty: v.boolean() }),
    runtime: v.object({ chromium: v.string(), host: v.string(), server: v.string(), dpr: v.number() }),
    captures: v.array(
        v.object({
            id: v.string(),
            profile: v.unknown(),
            fixtures: v.array(v.object({ path: v.string(), sha256: digest })),
            sha256: v.nullable(digest),
        }),
    ),
});
export type TRuntime = v.InferOutput<typeof baselineSchema>['runtime'];

export async function readBaseline(dir: string) {
    const data = v.parse(baselineSchema, JSON.parse(await readFile(join(dir, 'manifest.json'), 'utf8')));
    const byId = new Map(data.captures.map((row) => [row.id, row]));
    if (byId.size !== data.captures.length) {
        throw new Error('Duplicate capture IDs in comparison manifest');
    }
    return { dir, checkout: data.checkout, runtime: data.runtime, byId };
}
export type TBaseline = Awaited<ReturnType<typeof readBaseline>>;

/** Count exact pixel changes. A one-level paint variation is visible in maxDelta too. */
export function pixelChanges(before: Buffer, after: Buffer) {
    const a = decode(before);
    const b = decode(after);
    const { width, height, channels } = a;
    if (width !== b.width || height !== b.height || channels !== b.channels || a.depth !== b.depth) {
        throw new Error('Different image dimensions or pixel format');
    }
    let pixels = 0,
        maxDelta = 0,
        left = width,
        top = height,
        right = 0,
        bottom = 0;
    for (let i = 0; i < width * height; i++) {
        let delta = 0;
        for (let c = 0; c < channels; c++) {
            const p = i * channels + c;
            delta = Math.max(delta, Math.abs(a.data[p]! - b.data[p]!));
        }
        if (delta) {
            pixels++;
            maxDelta = Math.max(maxDelta, delta);
            const x = i % width,
                y = Math.floor(i / width);
            left = Math.min(left, x);
            top = Math.min(top, y);
            right = Math.max(right, x);
            bottom = Math.max(bottom, y);
        }
    }
    return { pixels, maxDelta, bounds: pixels ? { left, top, right, bottom } : null };
}

export async function compareCapture(before: TBaseline, runtime: TRuntime, out: string, capture: TCapture) {
    const previous = before.byId.get(capture.id);
    if (!previous?.sha256 || !capture.image) {
        return { status: 'missing', reason: 'No successful matching capture in both runs' } as const;
    }
    if (
        !isDeepStrictEqual(runtime, before.runtime) ||
        !isDeepStrictEqual(previous.profile, capture.profile) ||
        !isDeepStrictEqual(previous.fixtures, capture.fixtures)
    ) {
        return { status: 'incompatible', reason: 'Different host, browser, server mode, profile or fixture' } as const;
    }
    try {
        const original = await readFile(join(before.dir, capture.image));
        if (sha256(original) !== previous.sha256) {
            throw new Error('Baseline PNG does not match its recorded hash');
        }
        if (previous.sha256 !== capture.sha256) {
            const delta = pixelChanges(original, await readFile(join(out, capture.image)));
            if (delta.pixels) {
                const image = `before/${capture.id}.png`;
                await writeFile(join(out, image), original);
                return { status: 'changed', image, ...delta } as const;
            }
        }
        return { status: 'identical' } as const;
    } catch (error) {
        return { status: 'unavailable', reason: error instanceof Error ? error.message : String(error) } as const;
    }
}

export type TReviewRow = TCapture & { rerun: string; comparison: Awaited<ReturnType<typeof compareCapture>> | null };

export interface ICaptureClassification {
    readonly kind: 'failed' | 'changed' | 'missing' | 'incompatible' | 'unavailable' | 'identical' | 'captured';
    readonly badge: string | null;
    readonly badgeTone: 'alert' | 'muted';
    readonly needsAttention: boolean;
    readonly subtle: boolean;
    readonly cliLabel: string;
    readonly description: string;
}

/**
 * Single classification rule for a visual-review capture used by the HTML
 * report, PNG contact sheets, and CLI log so status priority never disagrees.
 */
export function classifyCapture(row: Pick<TReviewRow, 'image' | 'error' | 'notes' | 'comparison'>): ICaptureClassification {
    const hasNotes = row.notes.length > 0;
    const diff = row.comparison;
    if (!row.image || row.error) {
        return {
            kind: 'failed',
            badge: 'FAILED',
            badgeTone: 'alert',
            needsAttention: true,
            subtle: false,
            cliLabel: row.error ?? 'failed',
            description: 'Capture failed',
        };
    }
    if (diff?.status === 'changed') {
        return {
            kind: 'changed',
            badge: hasNotes ? 'CHANGED*' : 'CHANGED',
            badgeTone: 'alert',
            needsAttention: true,
            subtle: !hasNotes && diff.maxDelta === 1,
            cliLabel: 'changed',
            description: `${diff.pixels.toLocaleString('en')} pixels changed · largest channel difference ${diff.maxDelta}/255`,
        };
    }
    if (diff && 'reason' in diff) {
        return {
            kind: diff.status,
            badge: diff.status.toUpperCase(),
            badgeTone: 'alert',
            needsAttention: true,
            subtle: false,
            cliLabel: diff.status,
            description: `Comparison ${diff.status} · ${diff.reason}`,
        };
    }
    const kind = diff?.status === 'identical' ? 'identical' : 'captured';
    return {
        kind,
        badge: hasNotes ? 'REVIEW' : kind === 'identical' ? 'IDENTICAL' : null,
        badgeTone: hasNotes ? 'alert' : 'muted',
        needsAttention: hasNotes,
        subtle: false,
        cliLabel: kind,
        description: kind === 'identical' ? 'Identical pixels' : 'Captured',
    };
}
