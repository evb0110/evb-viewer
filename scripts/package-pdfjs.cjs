const {mkdirSync, readFileSync, statSync, writeFileSync} = require('node:fs');
const path = require('node:path');

const PACKAGED_PDF = 'nuxt-output/public/pdf';
const STAGED_MANIFEST = '.tmp/packaged-pdf';
const SNAPSHOT_ID = /^[a-f0-9]{64}$/u;
// PDF.js scripting is never enabled on desktop and pdf.sandbox.mjs is already
// excluded, so the QuickJS sandbox evaluator is unused in packaged apps.
const EXCLUDED_DESKTOP_PDFJS_RELATIVE_PATTERN = /^wasm\/quickjs-eval\./u;

/** @param {string} relativePath */
function isExcludedDesktopPdfjsSnapshotEntry(relativePath) {
    return EXCLUDED_DESKTOP_PDFJS_RELATIVE_PATTERN.test(relativePath.split(path.sep).join('/'));
}

/** @param {string} publicRoot */
function readActivePdfjsSnapshot(publicRoot) {
    const ids = JSON.parse(readFileSync(path.join(publicRoot, 'pdf/assets.json'), 'utf8'));
    const active = Array.isArray(ids) ? ids[0] : undefined;
    if (typeof active !== 'string' || !SNAPSHOT_ID.test(active)) {
        throw new Error('pdf/assets.json names no current PDF.js snapshot');
    }
    if (!statSync(path.join(publicRoot, 'pdf', active)).isDirectory()) {
        throw new Error(`Current PDF.js snapshot is not a directory: ${active}`);
    }
    return active;
}

/** @param {string} active */
function activePdfjsManifest(active) {
    return `${JSON.stringify([active])}\n`;
}

exports.readActivePdfjsSnapshot = readActivePdfjsSnapshot;
exports.activePdfjsManifest = activePdfjsManifest;
exports.isExcludedDesktopPdfjsSnapshotEntry = isExcludedDesktopPdfjsSnapshotEntry;

/** @param {{packager: {projectDir: string, config: {files: (string | {from: string, to: string, filter: string[]})[]}}}} context */
exports.default = function packagePdfjs({packager}) {
    const root = packager.projectDir;
    const active = readActivePdfjsSnapshot(path.join(root, 'nuxt-output/public'));
    mkdirSync(path.join(root, STAGED_MANIFEST), {recursive: true});
    writeFileSync(path.join(root, STAGED_MANIFEST, 'assets.json'), activePdfjsManifest(active));
    const filteredFiles = packager.config.files.filter((entry) => typeof entry === 'string' || entry.to !== PACKAGED_PDF);
    packager.config.files = [
        ...filteredFiles,
        {from: PACKAGED_PDF, to: PACKAGED_PDF, filter: [`${active}/**/*`, `!${active}/wasm/quickjs-eval.*`]},
        {from: STAGED_MANIFEST, to: PACKAGED_PDF, filter: ['assets.json']},
    ];
};
