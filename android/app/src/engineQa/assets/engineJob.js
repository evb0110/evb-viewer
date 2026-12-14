// Fixed operations on signed, packaged module workers. The worker protocols
// validate payloads and own the WASM, model identity and image algorithms.
async function runEngineJob(kind, workerUrl, source, recipe, progress, report) {
    const started = performance.now();
    const worker = new Worker(workerUrl, { type: 'module' });
    let nextId = 0;
    function run(type, payload) {
        return new Promise((resolve, reject) => {
            const id = ++nextId;
            worker.onmessage = ({ data }) => {
                // The same port carries speculative compiled-module notices.
                if (data.id !== id) return;
                if (!data.ok) {
                    reject(new Error(data.error || 'Worker rejected operation'));
                    return;
                }
                resolve(data.data);
            };
            worker.onerror = reject;
            worker.onmessageerror = reject;
            worker.postMessage({ id, type, payload });
        });
    }
    async function qpdf(command, input) {
        const result = await run('run', { command, input });
        if (result.exitCode !== 0) throw new Error('qpdf failed');
        return result;
    }

    const cleanup = [];
    try {
        if (kind === 'PAGE_OPS') {
            const pages = (await qpdf('page-count', source)).stdout.trim();
            if (!/^[1-9]\d*$/u.test(pages)) throw new Error('Invalid page count');
            await progress(15);
            const { output } = await qpdf('lossless-rewrite', source);
            await progress(80);
            if (!(output instanceof Uint8Array) || (await qpdf('page-count', output)).stdout.trim() !== pages) {
                throw new Error('Output verification failed');
            }
            return output;
        }
        if (kind === 'SCAN_CLEANUP') {
            const image = new Uint8Array(await source.arrayBuffer());
            await progress(10);
            const result = await run('preprocess', { image, mode: 'clean', dpi: 300 });
            if (result.failure || result.preprocessedSize) throw new Error('Cleanup declined the raster');
            return result.image;
        }
        if (kind !== 'OCR') throw new Error('Unsupported operation');
        // The existing worker consumes a pinned Cache Storage entry. The
        // native model is authoritative; a temporary import is scoped to
        // this execution and never removes a pre-existing model.
        const cache = await caches.open('evb-ocr-models-v1');
        for (const { code, url } of recipe.models) {
            if (await cache.match(url)) continue;
            const response = await fetch('/_evb/models/' + code + '.traineddata');
            if (!response.ok) throw new Error('Verified model missing');
            await cache.put(url, response);
            cleanup.push(() => cache.delete(url));
        }
        await progress(20);
        const count = recipe.batch ? 10 : 1;
        if (source.size !== count * recipe.pageBytes) throw new Error('Invalid qualification image sequence');
        const pages = [];
        const times = [];
        for (let page = 0; page < count; page++) {
            const start = page * recipe.pageBytes;
            const image = new Uint8Array(await source.slice(start, start + recipe.pageBytes).arrayBuffer());
            const result = await run('recognize', { image, passes: [recipe.pass] });
            const hocr = result.passes[0].outputs[0];
            if (count === 1) return hocr;
            pages.push(new TextDecoder('utf-8', { fatal: true }).decode(hocr));
            times.push(Math.round(performance.now() - started));
            await progress(20 + 7 * pages.length);
        }
        await report(times);
        return new TextEncoder().encode(JSON.stringify(pages));
    } finally {
        worker.terminate();
        await Promise.all(cleanup.map((clear) => clear()));
    }
}
