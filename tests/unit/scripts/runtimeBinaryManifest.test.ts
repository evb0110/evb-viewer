import {describe, expect, it} from 'vitest';
import {computeRuntimeBinaryManifestSha256, validateRuntimeBinaryManifest} from '@scripts/runtimeBinaryArchive';
import {RUNTIME_BINARY_MANIFEST, TESSDATA_RUNTIME_DATA_ENTRY} from '@scripts/runtimeBinaryManifest';
import {assertAllowedRuntimeBinaryDownloadRedirect} from '@scripts/fetchRuntimeBinaries';
import {validateRuntimeBinaryArchivePaths} from '@scripts/validateRuntimeBinaryArchivePaths';

describe('runtime binary manifest', () => {
    it('tracks tessdata as the sole pinned runtime data archive with no binary families', () => {
        expect(validateRuntimeBinaryManifest(RUNTIME_BINARY_MANIFEST)).toBe(RUNTIME_BINARY_MANIFEST);
        expect(RUNTIME_BINARY_MANIFEST.entries).toEqual([]);
        expect(RUNTIME_BINARY_MANIFEST.dataEntries).toEqual([TESSDATA_RUNTIME_DATA_ENTRY]);
        expect(computeRuntimeBinaryManifestSha256(RUNTIME_BINARY_MANIFEST.entries, RUNTIME_BINARY_MANIFEST.dataEntries)).toBe(
            RUNTIME_BINARY_MANIFEST.manifestSha256,
        );
    });

    it('binds the tessdata archive to the repository release asset', () => {
        expect(TESSDATA_RUNTIME_DATA_ENTRY.archiveUrl).toMatch(/\/tesseract-tessdata(?:-v\d+)?\.tar\.gz$/u);
        expect(TESSDATA_RUNTIME_DATA_ENTRY.resourceRoot).toBe('tesseract/tessdata');
    });

    it('rejects a changed archive URL under the fixed manifest identity', () => {
        expect(() =>
            validateRuntimeBinaryManifest({
                ...RUNTIME_BINARY_MANIFEST,
                dataEntries: [
                    {
                        ...TESSDATA_RUNTIME_DATA_ENTRY,
                        archiveUrl: 'https://example.test/replaced-runtime.tar.gz',
                    },
                ],
            }),
        ).toThrow('does not match');
    });

    it('rejects unsafe archive paths before extraction', () => {
        expect(
            validateRuntimeBinaryArchivePaths(['tesseract/tessdata/eng.traineddata', 'tesseract/tessdata/rus.traineddata']),
        ).toHaveLength(2);
        expect(() => validateRuntimeBinaryArchivePaths(['tesseract/tessdata/../../escape'])).toThrow('safe relative path');
    });

    it('keeps redirects constrained to GitHub release assets', () => {
        expect(
            assertAllowedRuntimeBinaryDownloadRedirect(
                TESSDATA_RUNTIME_DATA_ENTRY.archiveUrl,
                'https://release-assets.githubusercontent.com/github-production-release-asset/archive',
            ),
        ).toContain('release-assets.githubusercontent.com');
        expect(() =>
            assertAllowedRuntimeBinaryDownloadRedirect(
                TESSDATA_RUNTIME_DATA_ENTRY.archiveUrl,
                'https://objects.example.test/runtime.tar.gz',
            ),
        ).toThrow('untrusted origin');
    });
});
