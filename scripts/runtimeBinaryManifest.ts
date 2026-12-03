import type {IRuntimeBinaryDataManifestEntry, IRuntimeBinaryManifest} from '@scripts/runtimeBinaryArchive';

const RUNTIME_ASSET_BASE_URL = 'https://github.com/evb0110/evb-viewer/releases/download';

const RUNTIME_ARCHIVES = {
    'tesseract-tessdata': {
        assetName: 'tesseract-tessdata-v4',
        archiveBytes: 361890675,
        archiveSha256: '233e9aef722141fcd4fe12c1f972e05fa4b2ac4103b753ee85bdf56838d69019',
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
    manifestSha256: 'dc25b2015475b705b496f506b5e981dd72c161988257c70a9044303e60b5285c',
};
