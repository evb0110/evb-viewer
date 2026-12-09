import type {IRuntimeBinaryDataManifestEntry, IRuntimeBinaryManifest} from '@scripts/runtimeBinaryArchive';

const RUNTIME_ASSET_BASE_URL = 'https://github.com/evb0110/evb-viewer/releases/download';

const RUNTIME_ARCHIVES = {
    'tesseract-tessdata': {
        assetName: 'tesseract-tessdata-v5',
        archiveBytes: 356609159,
        archiveSha256: 'ec16cdf753612b2a4d33ec0a99030f0ed0c5cbc830fdb06af22cfbdd6a97cc68',
    },
} as const;

function archiveUrl(name: string, releaseName = 'runtime-binaries-v1') {
    return `${RUNTIME_ASSET_BASE_URL}/${releaseName}/${name}.tar.gz`;
}

export const TESSDATA_RUNTIME_DATA_ENTRY: IRuntimeBinaryDataManifestEntry = {
    archiveKind: 'tar.gz',
    archiveBytes: RUNTIME_ARCHIVES['tesseract-tessdata'].archiveBytes,
    archiveSha256: RUNTIME_ARCHIVES['tesseract-tessdata'].archiveSha256,
    archiveUrl: archiveUrl(RUNTIME_ARCHIVES['tesseract-tessdata'].assetName),
    resourceRoot: 'tesseract/tessdata',
};

export const RUNTIME_BINARY_MANIFEST: IRuntimeBinaryManifest = {
    entries: [],
    dataEntries: [TESSDATA_RUNTIME_DATA_ENTRY],
    manifestSha256: '596c4aa50742e282f6157f2a758b2a25eb3c169f0b4921a9f06e3035eb969fa0',
};
