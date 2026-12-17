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
