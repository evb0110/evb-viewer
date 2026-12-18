import type { Browser, Page } from 'playwright';

export interface IWorkerReplyHold {
    hold(): void;
    release(): void;
}

/**
 * Lets a page defer the replies of its workers, so a paint that waits for
 * an image decode stays outstanding for as long as the test needs.
 * In the page: `Reflect.get(window, '__workerReplyHold') as IWorkerReplyHold`.
 */
export async function installWorkerReplyHold(page: Page) {
    await page.addInitScript(() => {
        const held: Array<() => void> = [];
        let holding = false;
        const replayed = new WeakSet<Event>();
        // The first listener on every worker defers its replies while held,
        // whether the page reads them through onmessage or addEventListener.
        class HeldWorker extends Worker {
            constructor(...args: ConstructorParameters<typeof Worker>) {
                super(...args);
                this.addEventListener('message', (event) => {
                    if (holding && !replayed.has(event)) {
                        event.stopImmediatePropagation();
                        held.push(() => {
                            const copy = new MessageEvent('message', { data: event.data, ports: [...event.ports] });
                            replayed.add(copy);
                            this.dispatchEvent(copy);
                        });
                    }
                });
            }
        }
        Reflect.set(window, 'Worker', HeldWorker);
        Reflect.set(window, '__workerReplyHold', {
            hold() {
                holding = true;
            },
            release() {
                holding = false;
                held.splice(0).forEach((deliver) => deliver());
            },
        });
    });
}

export function releaseWorkerReplies(page: Page) {
    return page.evaluate(() => (Reflect.get(window, '__workerReplyHold') as IWorkerReplyHold).release());
}

/** A JPEG of random pixels; every raster density decodes it separately. */
export async function noiseJpeg(browser: Browser, side: number) {
    const encoder = await browser.newPage();
    try {
        const base64 = await encoder.evaluate(async (size) => {
            const canvas = new OffscreenCanvas(size, size);
            const context = canvas.getContext('2d')!;
            const image = context.createImageData(size, size);
            for (let offset = 0; offset < image.data.length; offset += 65_536) {
                crypto.getRandomValues(image.data.subarray(offset, offset + 65_536));
            }
            context.putImageData(image, 0, 0);
            const blob = await canvas.convertToBlob({ type: 'image/jpeg', quality: 0.9 });
            return new Uint8Array(await blob.arrayBuffer()).toBase64();
        }, side);
        return Buffer.from(base64, 'base64');
    } finally {
        await encoder.close();
    }
}
