const output = window.EvbEngineOutput;
const { kind, worker } = document.currentScript.dataset;
function send(frame) {
    return new Promise((resolve) => {
        output.onmessage = () => resolve();
        output.postMessage(frame);
    });
}

async function execute() {
    const response = await fetch('/input');
    if (!response.ok) throw new Error('Missing input');
    const recipe = kind === 'OCR' ? await (await fetch('/recipe')).json() : null;
    const bytes = await runEngineJob(
        kind,
        worker,
        await response.blob(),
        recipe,
        (percent) => send('progress:' + percent),
        (times) => send('pages:' + times.join(',')),
    );
    if (!(bytes instanceof Uint8Array) || !bytes.length) throw new Error('Missing output');
    await send('size:' + bytes.byteLength);
    const chunk = 1024 * 1024;
    for (let offset = 0; offset < bytes.byteLength; offset += chunk) {
        await send(bytes.slice(offset, offset + chunk).buffer);
    }
    output.postMessage('complete');
}

execute().catch(() => output.postMessage('failure'));
