import { describe, expect, it } from 'vitest';
import { TESSDATA_RUNTIME_DATA_ENTRY } from '@scripts/runtimeBinaryManifest';
import { assertAllowedRuntimeBinaryDownloadRedirect } from '@scripts/fetchRuntimeBinaries';
import { validateRuntimeBinaryArchivePaths } from '@scripts/validateRuntimeBinaryArchivePaths';

describe('runtime binary manifest', () => {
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
