import type {IRuntimeBinaryDataManifestEntry, IRuntimeBinaryManifest} from '@scripts/runtimeBinaryArchive';

const RUNTIME_ASSET_BASE_URL = 'https://github.com/evb0110/evb-viewer/releases/download';

const RUNTIME_ARCHIVES = {
    'tesseract-tessdata': {
        assetName: 'tesseract-tessdata-v6',
        archiveBytes: 356609053,
        archiveSha256: '9923b664da32e6d68dd2922a55efc404d860863ce59006e6d08bb2ef4c92324e',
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
    manifestSha256: '858925bac6344b81a2fe2f2fe4f8a8d2c221e003b106f25ea257d4e13d94406e',
};
