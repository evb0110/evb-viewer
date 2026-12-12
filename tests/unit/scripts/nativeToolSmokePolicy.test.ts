import { describe, expect, it } from 'vitest';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
import { resolve } from 'node:path';
import type {
    ELECTRON_BUILDER_PLATFORM_KEYS,
    GLOBAL_PACKAGED_RESOURCES,
    getPackagedNativeToolFamilies,
} from '@scripts/nativeResourceManifest';

const requireScript = createRequire(import.meta.url);
const { validateReleaseTargetManifest } = requireScript(resolve(process.cwd(), 'scripts/release/generated-release-targets.cjs')) as {
    validateReleaseTargetManifest: (value: unknown) => unknown;
};

const { assertPackagedToolSmoke, RELEASE_TARGET_MANIFEST } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/release/native-tool-smoke-policy.mjs')).href
)) as {
    assertPackagedToolSmoke: (toolName: string, exitCode: number, output: string) => void;
    RELEASE_TARGET_MANIFEST: {
        families: ReturnType<typeof getPackagedNativeToolFamilies>;
        globalResources: typeof GLOBAL_PACKAGED_RESOURCES;
        platformArches: readonly string[];
        schemaVersion: number;
        electronBuilderPlatformKeys: typeof ELECTRON_BUILDER_PLATFORM_KEYS;
        signing: {
            entitlementsPathSegments: readonly string[];
            executableRoots: ReadonlyArray<readonly string[]>;
            platforms: readonly string[];
        };
    };
};

function manifestWithMutation(path: ReadonlyArray<number | string>, value: unknown) {
    const manifest: unknown = structuredClone(RELEASE_TARGET_MANIFEST);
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

describe('native tool smoke policy', () => {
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
    it('requires both an allowed exit code and recognizable output', () => {
        expect(() => assertPackagedToolSmoke('pdf-print-dialog', 0, 'evb-pdf-print-dialog 1.0.0')).not.toThrow();
        expect(() => assertPackagedToolSmoke('pdftoppm', 0, 'pdftoppm version 25.0.0')).toThrow(
            'Unsupported packaged tool smoke policy "pdftoppm"',
        );
        expect(() => assertPackagedToolSmoke('pdftotext', 0, 'pdftotext version 25.0.0')).toThrow(
            'Unsupported packaged tool smoke policy "pdftotext"',
        );
        expect(() => assertPackagedToolSmoke('evb-scan-cleanup', 0, 'evb-scan-cleanup 0.1.0')).toThrow(
            'Unsupported packaged tool smoke policy "evb-scan-cleanup"',
        );
        expect(() => assertPackagedToolSmoke('pdfinfo', 0, 'pdfinfo version 25.0.0')).toThrow(
            'Unsupported packaged tool smoke policy "pdfinfo"',
        );
        expect(() => assertPackagedToolSmoke('evb-pdf-image-combine', 0, 'evb-pdf-image-combine 0.1.0')).toThrow(
            'Unsupported packaged tool smoke policy "evb-pdf-image-combine"',
        );
        expect(() => assertPackagedToolSmoke('evb-pdf-image-combine-compact-manifest', 1, 'Missing --compact-manifest value')).toThrow(
            'Unsupported packaged tool smoke policy "evb-pdf-image-combine-compact-manifest"',
        );
        expect(() => assertPackagedToolSmoke('pdf-print-dialog', 2, 'evb-pdf-print-dialog 1.0.0')).toThrow(
            'Packaged tool smoke test failed (pdf-print-dialog) with exit code 2',
        );
        expect(() => assertPackagedToolSmoke('pdf-print-dialog', 0, 'unexpected output')).toThrow(
            'Packaged tool smoke test output for pdf-print-dialog did not match any expected signature',
        );
    });
});
