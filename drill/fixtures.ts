/** Synthetic documents only. Usage: fixtures.ts DIR */
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { PDFDocument, PDFHexString, PDFName, type PDFRef, rgb, StandardFonts } from 'pdf-lib';

const dir = process.argv[2]!;
mkdirSync(dir, { recursive: true });
async function pdf(name: string, pages: number, hue: number) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    for (let n = 1; n <= pages; n++) {
        const page = doc.addPage([612, 792]);
        page.drawRectangle({ x: 0, y: 762, width: 612, height: 30, color: rgb(hue, 0.6, 1 - hue) });
        ['Drill text', 'second line', 'third line'].forEach((label, i) =>
            page.drawText(`${label} of ${name} page ${n}`, { x: 72, y: 700 - i * 40, size: 20, font }),
        );
    }
    writeFileSync(join(dir, `${name}.pdf`), await doc.save());
}
function crc(b: Buffer) {
    let c = ~0;
    for (const x of b) {
        c ^= x;
        for (let k = 0; k < 8; k++) {
            c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
        }
    }
    return ~c >>> 0;
}
function chunk(type: string, data: Buffer) {
    const body = Buffer.concat([Buffer.from(type), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(crc(body), body.length + 4);
    return out;
}
function png(name: string, w: number, h: number) {
    const raw = Buffer.alloc((w * 3 + 1) * h);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            raw.set([(230 - (y / h) * 90) | 0, 240, (200 + (x / w) * 50) | 0], y * (w * 3 + 1) + 1 + x * 3);
        }
    }
    const head = Buffer.alloc(13);
    head.writeUInt32BE(w, 0);
    head.writeUInt32BE(h, 4);
    head.set([8, 2, 0, 0, 0], 8);
    writeFileSync(
        join(dir, name),
        Buffer.concat([
            Buffer.from('89504e470d0a1a0a', 'hex'),
            chunk('IHDR', head),
            chunk('IDAT', deflateSync(raw)),
            chunk('IEND', Buffer.alloc(0)),
        ]),
    );
}
await pdf('reading', 12, 0.2);
await pdf('bookmarks', 8, 0.5);
await pdf('edited', 4, 0.8);
await pdf('comments', 5, 0.1);
await pdf('labels', 6, 0.3);
await pdf('opening', 6, 0.4);
await pdf('open-comment', 3, 0.6);
for (const [i, n] of ['recent-one', 'recent-two', 'recent-three'].entries()) {
    await pdf(n, 2, i / 3);
}
png('new-document.png', 800, 1000);

/** A document that already has nested bookmarks, own page labels and opening page 2 in the file. */
async function structured(name: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    for (let n = 1; n <= 6; n++) {
        const page = doc.addPage([612, 792]);
        ['Drill text', 'second line', 'third line'].forEach((label, i) =>
            page.drawText(`${label} of ${name} page ${n}`, { x: 72, y: 700 - i * 40, size: 20, font }),
        );
    }
    const pages = doc.getPages().map((p) => p.ref);
    const { context } = doc;
    const [root, part, chapter, section, end] = Array.from({ length: 5 }, () => context.nextRef()) as [
        PDFRef,
        PDFRef,
        PDFRef,
        PDFRef,
        PDFRef,
    ];
    const item = (title: string, page: number, links: Record<string, PDFRef | number>) =>
        context.obj({ Title: PDFHexString.fromText(title), Dest: [pages[page - 1]!, 'XYZ', null, null, null], ...links });
    context.assign(root, context.obj({ Type: 'Outlines', First: part, Last: end, Count: 4 }));
    context.assign(part, item('Part one', 1, { Parent: root, Next: end, First: chapter, Last: chapter, Count: 2 }));
    context.assign(chapter, item('Chapter inside', 3, { Parent: part, First: section, Last: section, Count: 1 }));
    context.assign(section, item('Section deep', 4, { Parent: chapter }));
    context.assign(end, item('The end', 6, { Parent: root, Prev: part }));
    doc.catalog.set(PDFName.of('Outlines'), root);
    doc.catalog.set(PDFName.of('PageLabels'), context.obj({ Nums: [0, { S: 'r' }, 2, { S: 'D', P: PDFHexString.fromText('B-'), St: 5 }] }));
    doc.catalog.set(PDFName.of('OpenAction'), context.obj([pages[1]!, 'Fit']));
    writeFileSync(join(dir, `${name}.pdf`), await doc.save());
}
await structured('structured');
await structured('structured-back');
