import { describe, expect, it } from 'vitest';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';

const requireScript = createRequire(import.meta.url);
const { manifest: releaseTargetManifest, validateReleaseTargetManifest } = requireScript(
    resolve(process.cwd(), 'scripts/release/generated-release-targets.cjs'),
) as {
    manifest: unknown;
    validateReleaseTargetManifest: (value: unknown) => unknown;
};

function manifestWithMutation(path: ReadonlyArray<number | string>, value: unknown) {
    const manifest: unknown = structuredClone(releaseTargetManifest);
    let cursor = manifest;
    for (const segment of path.slice(0, -1)) {
        if (typeof cursor !== 'object' || cursor === null) {
            throw new Error(`Cannot mutate manifest path: ${path.join('.')}`);
        }
        cursor = Reflect.get(cursor, String(segment));
    }
    if (typeof cursor !== 'object' || cursor === null) {
        throw new Error(`Cannot mutate manifest path: ${path.join('.')}`);
    }
    Reflect.set(cursor, String(path.at(-1)), value);
    return manifest;
}

describe('release target manifest validation', () => {
    it.each([
        {
            branch: 'family path',
            error: 'Invalid family',
            path: ['families', 0, 'sourceRootSegments'],
            value: ['..'],
        },
        {
            branch: 'entry path',
            error: 'Invalid packaged entry',
            path: ['families', 0, 'packagedEntries', 0, 'pathSegments'],
            value: ['../binary'],
        },
        {
            branch: 'signing entitlement path',
            error: 'Invalid signing inputs',
            path: ['signing', 'entitlementsPathSegments'],
            value: ['..'],
        },
    ])('rejects invalid $branch at the disk trust boundary', ({ error, path, value }) => {
        expect(() => validateReleaseTargetManifest(manifestWithMutation(path, value))).toThrow(error);
    });
});
