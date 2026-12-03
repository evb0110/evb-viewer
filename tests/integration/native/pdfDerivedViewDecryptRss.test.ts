import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, open, rm, stat} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runDesktopQpdfWasm, shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
import {
    createPdfDerivedView,
    estimatePdfDecryptDerivedViewMemoryBytes,
    PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES,
} from '@electron/pdf/pdfDerivedView';
import {JobBroker} from '@electron/resources/jobBroker';

const MIB = 1024 * 1024;

async function createEncryptedPdf(root: string, numStreams: number, streamBytes: number) {
    const plainPath = join(root, 'plain.pdf');
    const encPath = join(root, 'encrypted.pdf');
    const refs = Array.from({length: numStreams}, (_, i) => `/S${i} ${4 + i} 0 R`).join(' ');
    const parts = [
        '%PDF-1.7\n',
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>\nendobj\n',
        `3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << >> /EVBPads << ${refs} >> >>\nendobj\n`,
    ];
    let pos = parts[0]!.length;
    const offs: number[] = [];
    for (let i = 1; i < parts.length; i += 1) {
        offs.push(pos);
        pos += parts[i]!.length;
    }
    const handle = await open(plainPath, 'w');
    try {
        await handle.write(Buffer.from(parts.join(''), 'ascii'), 0, pos, 0);
        const objEnd = Buffer.from('\nendstream\nendobj\n', 'ascii');
        for (let i = 0; i < numStreams; i += 1) {
            offs.push(pos);
            const head = Buffer.from(`${4 + i} 0 obj\n<< /Length ${streamBytes} >>\nstream\n`, 'ascii');
            await handle.write(head, 0, head.byteLength, pos);
            pos += head.byteLength + streamBytes;
            await handle.write(objEnd, 0, objEnd.byteLength, pos);
            pos += objEnd.byteLength;
        }
        const xrefOff = pos;
        const trailer = Buffer.from(
            `xref\n0 ${4 + numStreams}\n0000000000 65535 f \n${offs
                .map((o) => `${String(o).padStart(10, '0')} 00000 n \n`)
                .join('')}trailer\n<< /Root 1 0 R /Size ${4 + numStreams} >>\nstartxref\n${xrefOff}\n%%EOF\n`,
            'ascii',
        );
        await handle.write(trailer, 0, trailer.byteLength, pos);
    } finally {
        await handle.close();
    }

    try {
        await runDesktopQpdfWasm([
            '--stream-data=preserve',
            '--object-streams=disable',
            '--encrypt',
            '',
            'owner',
            '256',
            '--',
            plainPath,
            encPath,
        ]);
    } finally {
        await rm(plainPath, {force: true}).catch(() => undefined);
    }
    return encPath;
}

describe.each([
    {name: 'multi-stream-128mib', numStreams: 64, streamBytes: 2 * MIB - 1024},
    {name: 'single-stream-127mib', numStreams: 1, streamBytes: 127 * MIB},
])('AES-256 R6 derived view ($name)', ({numStreams, streamBytes}) => {
    let root = '';
    let scratchRoot = '';
    let encryptedPath = '';

    beforeAll(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-pdf-decrypt-rss-'));
        scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot);
        try {
            encryptedPath = await createEncryptedPdf(root, numStreams, streamBytes);
        } finally {
            await shutdownQpdfWasmWorkers();
        }
    });

    afterAll(async () => {
        await shutdownPdfPageOpsWorkers();
        if (root) {
            await rm(root, {recursive: true, force: true});
        }
    });

    it('keeps peak incremental decrypt RSS below the D23 charge', async () => {
        const encStat = await stat(encryptedPath);
        expect(encStat.size).toBeGreaterThanOrEqual(127 * MIB);
        expect(encStat.size).toBeLessThanOrEqual(PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES);

        const chargeBytes = estimatePdfDecryptDerivedViewMemoryBytes(encStat.size);
        expect(chargeBytes).toBe(encStat.size * 5 + 64 * MIB);

        const broker = new JobBroker({
            cpuTokens: 2,
            estimatedResidentBytes: 896 * MIB,
            nativeProcesses: 2,
            ioWeight: 8,
        });
        const rssStart = process.memoryUsage().rss;
        let peakRss = rssStart;
        const sampler = setInterval(() => {
            peakRss = Math.max(peakRss, process.memoryUsage().rss);
        }, 20);
        let view;
        try {
            view = await createPdfDerivedView({
                kind: 'decrypt-empty-password',
                sourcePath: encryptedPath,
                scratchRoot,
                broker,
            });
        } finally {
            clearInterval(sampler);
        }
        peakRss = Math.max(peakRss, process.memoryUsage().rss);
        try {
            expect(view.wasEncrypted).toBe(true);
            expect(view.encryptionRevision).toBe(6);
            expect(peakRss - rssStart).toBeLessThan(chargeBytes);
        } finally {
            await view.dispose();
        }
        expect(existsSync(view.stageDir)).toBe(false);
        expect(broker.getSnapshot().active).toBe(0);
    });
});
