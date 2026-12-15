import { mkdir, writeFile } from 'node:fs/promises';
import { PDFDocument, StandardFonts, rgb } from 'pdf-lib';
import { cutterPrints } from '../guides/harbor.mjs';

export const dir = '.devkit/extract-pages';
await mkdir(dir, { recursive: true });
const pdf = await PDFDocument.create();
const print = process.argv[2] === 'phone' ? await cutterPrints(pdf) : undefined;
const face = await pdf.embedFont(StandardFonts.HelveticaBold);
const ink = (hex) => rgb(...hex.match(/../g).map((v) => parseInt(v, 16) / 255));
const colors = ['2D6579', 'C64F32', '0C766A', '855780', '2549A0', '556E3C'];
for (let i = 0; i < colors.length; i++) {
    const p = pdf.addPage([600, 330]);
    const color = ink(colors[i]);
    p.drawRectangle({ x: 0, y: 0, width: 600, height: 330, color: ink('fff9e9') });
    p.drawText('ATLAS', { x: 95, y: 282, font: face, size: 18, color });
    p.drawText(String(i + 1), { x: 24, y: 76, size: 210, font: face, color });
    p.drawCircle({ x: print ? 375 : 390 + i * 22, y: print ? 189 : 208 + (i % 2) * 26, size: print ? 117 : 60, color: ink('ffc567') });
    for (let k = 0; k < 3; k++) {
        let path = 'M 0 0 ';
        for (let x = 0; x <= 600; x += 5) {
            const y = 25 + 100 * (x / 600) + Math.sin(x / 58 + i * 4 + k) * Math.min(55, x / 6) + (1 - k) * 43 * (x / 600);
            path += 'L ' + x + ' ' + -y + ' ';
        }
        p.drawSvgPath(path + 'L 600 0 Z', { x: 0, y: 0, color, opacity: 0.4 + k * 0.25 });
    }
    print?.(p, i);
}
export const fixture = dir + '/Atlas.pdf';
await writeFile(fixture, await pdf.save());
