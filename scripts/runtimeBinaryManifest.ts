import type { IRuntimeBinaryDataManifestEntry, IRuntimeBinaryManifest } from '@scripts/runtimeBinaryArchive';

const RUNTIME_ASSET_BASE_URL = 'https://github.com/evb0110/evb-viewer/releases/download';

const RUNTIME_ARCHIVES = {
    'tesseract-tessdata': {
        assetName: 'tesseract-tessdata-v7',
        archiveBytes: 211389123,
        archiveSha256: '38bf9920b8e1fc92b4de4394c46b76cc68a37038417370211a85b71af33fb7f4',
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
    manifestSha256: '5f8268379169ebf4d54adc1496fc328e5b5b9a2b9a9687a7625baed51d9af8a8',
};
