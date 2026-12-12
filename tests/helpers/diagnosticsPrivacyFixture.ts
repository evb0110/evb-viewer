import { createHash } from 'node:crypto';
import { posix, win32 } from 'node:path';

export const privacyPaths = [
    '/private/pw02c-posix/pw02c-posix-document.pdf',
    String.raw`Q:\pw02c-drive\pw02c-drive-document.pdf`,
    String.raw`\\pw02c-server\pw02c-share\pw02c-unc-document.pdf`,
    '/私有/pw02c-unicode/契約-пароль.pdf',
];

export const pdfCanaryBytes = Buffer.from('%PDF-1.7\npw02c-private-pdf-content\n%%EOF\n');
const sourceSha256 = createHash('sha256').update(pdfCanaryBytes).digest('hex');
const password = 'pw02c-secret-password';
const selector = '[data-document="pw02c-private-selector"]';
const appMarkerLookalike = '~/Docs/_nuxt/Contract.pdf';
export const privateText = [
    ...privacyPaths,
    pdfCanaryBytes.toString(),
    pdfCanaryBytes.toString('base64'),
    `--password=${password}`,
    selector,
    appMarkerLookalike,
].join(' ');

export const privatePayload = {
    paths: privacyPaths,
    pdfBytes: [...pdfCanaryBytes],
    pdfBase64: pdfCanaryBytes.toString('base64'),
    pdfText: pdfCanaryBytes.toString(),
    argv: ['--password', password],
    selector,
    sourceHash: sourceSha256,
};

export const privacyCanaries = [
    ...privacyPaths,
    ...privacyPaths.map((path) => win32.basename(posix.basename(path))),
    '%PDF-1.7',
    'pw02c-private-pdf-content',
    pdfCanaryBytes.toString('base64'),
    [...pdfCanaryBytes].join(','),
    password,
    'pw02c-private-selector',
    appMarkerLookalike,
    'Contract.pdf',
    sourceSha256,
    sourceSha256.slice(0, 16),
    'pw02c-fake-screenshot-pixels',
    'pw02c-inherited-text',
];

export function viewerBugReportFixture() {
    const observedAt = Date.parse('2026-12-05T11:22:33.444Z');
    const viewerState = { continuousScroll: true, viewMode: 'facing', zoomMode: 'fit-width' };
    return {
        schemaVersion: 2,
        appVersion: '0.1.459',
        capturedAt: '2026-12-05T11:22:33.444Z',
        checkpointShape: {
            version: 1,
            activeTabIndex: 0,
            paneCount: 1,
            tabCount: 1,
            tabs: [{ currentPage: 3, isActive: true, isDirty: false, paneIndex: 0, zoom: 1.25, zoomMode: 'fit-width' }],
        },
        devicePixelRatio: 2,
        document: { pageCount: 7 },
        invariantReport: {
            observed: {
                annotationIds: ['annotation-1'],
                noteWindowAnnotationIds: ['annotation-1'],
                mountedPageNumbers: [4, 2, 3],
                pageIndicator: 3,
            },
            observedAt,
            skipped: [{ id: 'A2-note-window-follows-anchor', reason: 'No open note' }],
            unresolved: [{ id: 'A2-anchor-offscreen' }],
            violations: [{ id: 'R1-toolbar-page-visible', message: 'Page indicator differs' }],
        },
        recentActions: [
            {
                type: 'pointerdown',
                target: 'button',
                startedAt: observedAt,
                viewerState,
                button: 0,
                pointInTarget: { x: 12, y: 34 },
                pointInViewport: null,
            },
            {
                type: 'key',
                target: 'input',
                startedAt: observedAt,
                viewerState,
                code: 'KeyP',
                altKey: false,
                ctrlKey: false,
                metaKey: false,
                shiftKey: false,
            },
        ],
        toolbar: { ...viewerState, currentPage: 3, totalPages: 7 },
        windowSize: { innerHeight: 800, innerWidth: 1200, outerHeight: 840, outerWidth: 1240 },
    };
}
