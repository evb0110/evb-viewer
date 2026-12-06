/** Delay the first real draft encode and observe every image the dialog publishes. Runs in the page. */
export function observeOptimizeDraft() {
    const state = {qualities: [] as number[], afterUrls: [] as string[], samples: 0, release: null as (() => void) | null};
    Reflect.set(window, '__optimizeDraftProbe', state);
    const postMessage = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (this: Worker, message: unknown, options?: StructuredSerializeOptions | Transferable[]) {
        const send = () => Reflect.apply(postMessage, this, options === undefined ? [message] : [message, options]);
        const request = message as {sample?: {png?: Uint8Array}; options?: {jpegQuality?: number}} | null;
        if (request?.sample?.png instanceof Uint8Array) {
            state.samples += 1;
        }
        const quality = request?.options?.jpegQuality;
        if (typeof quality === 'number') {
            state.qualities.push(quality);
            if (state.qualities.length === 1) {
                state.release = send;
                return;
            }
        }
        send();
    };

    const afterSelector = '[data-testid="optimize-pdf-draft"] [data-testid="optimize-pdf-preview-after"]';
    new MutationObserver(() => {
        const image = document.querySelector<HTMLImageElement>(afterSelector);
        if (image && image.src !== state.afterUrls.at(-1)) {
            state.afterUrls.push(image.src);
        }
    }).observe(document.body, {subtree: true, childList: true, attributes: true, attributeFilter: ['src']});
}

export function readOptimizeDraftProbe() {
    const {qualities, afterUrls, samples} = Reflect.get(window, '__optimizeDraftProbe') as {
        qualities: number[];
        afterUrls: string[];
        samples: number;
    };
    return {qualities, afterUrls, samples};
}

export function releaseFirstOptimizeDraftEncode() {
    (Reflect.get(window, '__optimizeDraftProbe') as {release: () => void}).release();
}

/** Compare decoded pixels, independently of the JPEG byte stream and individual object URLs. */
export async function readOptimizeDraftPixels() {
    const image = document.querySelector<HTMLImageElement>('[data-testid="optimize-pdf-draft"] [data-testid="optimize-pdf-preview-after"]');
    if (!image) {
        return null;
    }
    await image.decode();
    const canvas = document.createElement('canvas');
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
    const context = canvas.getContext('2d')!;
    context.drawImage(image, 0, 0);
    const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
    return Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', pixels)));
}
