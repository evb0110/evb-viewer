import { buildQpdfRewriteReplayReceipt, QPDF_REWRITE_REPLAY_PINS } from '@contracts/diagnostics/replayReceipt';
import { pdfCanaryBytes, privacyPaths, privatePayload, privateText } from './diagnosticsPrivacyFixture';

export const genuineAppFrame = 'app:///app.asar/dist-electron/main-chunk-save.js';

export function sentryPrivacyFixture() {
    const nested = { ...privatePayload, message: privateText };
    const receipt = buildQpdfRewriteReplayReceipt({
        wasmSha256: QPDF_REWRITE_REPLAY_PINS.wasm,
        glueSha256: QPDF_REWRITE_REPLAY_PINS.glue,
        mode: 'desktop-node-wasm',
        threads: 1,
    });
    if (receipt === null) {
        throw new Error('Expected the registered qpdf replay receipt');
    }

    const event = {
        message: privateText,
        tags: { diagnostic_code: 'MAIN_SAVE_FAILED', document: privateText, 'event.process': nested },
        release: 'evb-viewer-desktop@1.2.3',
        environment: 'production',
        dist: nested,
        extra: { replayReceipt: receipt, ...nested },
        replayReceipt: receipt,
        breadcrumbs: [{ category: 'console', message: privateText, data: nested }],
        contexts: {
            app: { app_version: '1.2.3', app_name: privateText },
            runtime: { name: 'Electron', version: nested },
            browser: { name: nested, version: '140.0.1' },
            os: { name: 'macOS', version: privateText },
            replayReceipt: receipt,
        },
        sdk: {
            name: 'sentry.javascript.electron',
            version: '7.20.0',
            integrations: ['NormalizePaths', privateText, nested],
            packages: [
                { name: 'npm:@sentry/electron', version: '7.20.0' },
                { name: 'npm:@sentry/core', version: nested },
            ],
        },
        exception: {
            values: [
                {
                    type: privateText,
                    value: privateText,
                    mechanism: { type: nested, handled: true, data: nested },
                    stacktrace: {
                        frames: [
                            {
                                filename: '/Applications/EVB Viewer.app/Contents/Resources/app.asar/dist-electron/main-chunk-save.js',
                                abs_path: genuineAppFrame,
                                function: 'persistDocument',
                                lineno: 1,
                            },
                            {
                                filename: '~/Docs/_nuxt/Contract.pdf',
                                abs_path: '/private/docs/app.asar/pw02c-posix-document.pdf',
                                function: privacyPaths[0],
                                lineno: nested,
                                vars: nested,
                            },
                            ...privacyPaths.map((path) => ({ filename: path, function: `could not read ${path}` })),
                        ],
                    },
                },
            ],
        },
        debug_meta: {
            images: [{ type: 'sourcemap', code_file: '~/Docs/_nuxt/Contract.pdf', debug_id: nested }],
        },
    };
    const attachments = [
        { filename: 'replay.v1.json', data: JSON.stringify(receipt) },
        { filename: 'private.pdf', data: pdfCanaryBytes },
    ];
    return { event, attachments };
}
