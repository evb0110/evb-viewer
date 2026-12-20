// Records the scan cleanup `settings` Electron's renderer sends to the engine, for the desktop port's
// parity test (`scan::settings::tests::engine_settings_match_electron`):
//   node desktop/scripts/export-scan-settings.mjs > desktop/tests/fixtures/scan-settings.json
// Run from a checkout with node_modules installed (the contracts import valibot and es-toolkit).
// Each case starts from `DEFAULT_SCAN_CLEANUP_PREFERENCES` with layout and output on Auto, edits it as the
// workspace does, and passes it through `SCAN_CLEANUP_OPTIONS_SCHEMA`, the main process's IPC decode,
// whose output is the engine's `settings`. The cases match `cases_built` in the Rust test, in order.
import { registerHooks } from 'node:module';

const packages = new URL('../../packages/', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(contracts|evb\/scan-cleanup)\/([\w/-]+)$/.exec(specifier);
        if (match) {
            const root = match[1] === 'contracts' ? 'contracts' : 'scan-cleanup';
            return nextResolve(new URL(`${root}/${match[2]}.ts`, packages).href, context);
        }
        return nextResolve(specifier, context);
    },
});

const v = await import('valibot');
const { DEFAULT_SCAN_CLEANUP_PREFERENCES, toPlainScanCleanupOptions } =
    await import('../../packages/contracts/scan-cleanup/scanCleanupSettings.ts');
const { getScanCleanupPageOverride, setScanCleanupPageOverride } =
    await import('../../packages/contracts/scan-cleanup/scanCleanupPageOverrides.ts');
const { SCAN_CLEANUP_OPTIONS_SCHEMA } = await import('../../packages/contracts/scan-cleanup/ipcRequestCodecs.ts');
const { createScanCleanupDetectionSignature, createScanCleanupPlacementAnchorCalibrationSignature } =
    await import('../../packages/contracts/scan-cleanup/createScanCleanupDetectionSignature.ts');

function base() {
    return toPlainScanCleanupOptions({
        ...structuredClone(DEFAULT_SCAN_CLEANUP_PREFERENCES),
        layoutMode: 'auto',
        outputMode: 'auto',
        pageOverrides: {},
    });
}

function editPage(options, page, edit) {
    const value = getScanCleanupPageOverride(options.pageOverrides, page);
    edit(value);
    setScanCleanupPageOverride(options.pageOverrides, page, value, options.marginsMm);
    return options;
}

const cases = [
    ['defaults', base()],
    ['wolf', { ...base(), binarization: 'wolf' }],
    ['sauvola-bw', { ...base(), binarization: 'sauvola', outputMode: 'bw' }],
    ['mixed', { ...base(), outputMode: 'mixed' }],
    [
        'manual-crop',
        editPage(base(), 2, (page) => {
            page.manualContentBoxes = {
                full: { rotationDegrees: 0, xNormalized: 0.1, yNormalized: 0.125, widthNormalized: 0.75, heightNormalized: 0.5 },
            };
        }),
    ],
    [
        'turned-spread',
        editPage(base(), 3, (page) => {
            page.rotationDegrees = 90;
            page.layoutOverride = 'spread';
            page.manualSplit = { xNormalized: 0.5, rotationDegrees: 90 };
            page.outputModeOverride = 'grayscale';
        }),
    ],
    [
        'redundant-page',
        editPage(base(), 4, (page) => {
            page.marginsMm = { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 };
        }),
    ],
    [
        'document',
        {
            ...base(),
            layoutMode: 'force-two-page',
            marginsMm: { leftMm: 8, topMm: 8, rightMm: 8, bottomMm: 8 },
            preserveOriginalQuality: true,
            matchPageSize: false,
            pageAlignment: 'center',
            despeckleLevel: 'aggressive',
            thickness: -2,
            skipBlankPages: true,
            readingOrder: 'rtl',
        },
    ],
];

const defaults = base();
const out = cases.map(([name, options]) => {
    const settings = v.parse(SCAN_CLEANUP_OPTIONS_SCHEMA, JSON.parse(JSON.stringify(options)));
    return {
        name,
        settings: JSON.parse(JSON.stringify(settings)),
        sameDetection: createScanCleanupDetectionSignature(settings) === createScanCleanupDetectionSignature(defaults),
        sameCalibration:
            createScanCleanupPlacementAnchorCalibrationSignature(settings) ===
            createScanCleanupPlacementAnchorCalibrationSignature(defaults),
    };
});
process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
