import { readFile } from 'node:fs/promises';

// Only the sample document contains the rendered artwork. Every button and
// page thumbnail must still come from an actual capture of the running viewer.
export async function cutterPrints(pdf) {
    const images = [];
    for (const color of [0, 1, 2]) {
        images.push(await pdf.embedPng(await readFile('.devkit/harbor/cutter-' + color + '.png')));
    }
    return (page, index) => {
        page.drawImage(images[index % images.length], { x: 225, y: 22, width: 344, height: 301 });
    };
}
