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
