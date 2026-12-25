// Stands in for the update addresses that 0.1.637 has compiled in. Runs only on the drill's own machine.
// feed.mjs FILES_DIR LATEST_JSON CERT KEY LOG CONTROL PORT ; CONTROL is a JSON file read at every request:
// { rate: bytes per second, cutAfter: bytes of the zip, down: true }
import { createServer } from 'node:https';
import { appendFileSync, createReadStream, existsSync, readFileSync, statSync } from 'node:fs';
import { basename, join } from 'node:path';
const [files, latest, cert, key, logFile, control, port] = process.argv.slice(2);
const version = process.env.NEW_VERSION;
if (!version) {
    throw new Error('NEW_VERSION is not set');
}
const log = (line) => appendFileSync(logFile, `${new Date().toISOString()} ${line}\n`);
const rules = () => {
    try {
        return JSON.parse(readFileSync(control, 'utf8'));
    } catch {
        return {};
    }
};
const server = createServer({ cert: readFileSync(cert), key: readFileSync(key) }, async (req, res) => {
    const host = req.headers.host ?? '';
    const path = new URL(req.url, 'https://x').pathname;
    const range = req.headers.range ?? '';
    const done = (status) => log(`${status} ${req.method} ${host}${path} ${range} [${req.headers['user-agent'] ?? ''}]`);
    if (rules().down) {
        done('cut');
        req.socket.destroy();
        return;
    }
    if (host === 'evb-viewer.com' && path === '/api/releases/latest') {
        done(200);
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(req.method === 'HEAD' ? undefined : readFileSync(latest));
        return;
    }
    const release =
        /^(?:\/evb0110\/evb-viewer\/releases\/download|\/api\/mss-backend\/api\/evb-viewer\/releases)\/v([\d.]+)\/([\w.-]+)$/u.exec(path);
    const file = release?.[1] === version && join(files, basename(release[2]));
    if (!file || !existsSync(file)) {
        done(404);
        res.writeHead(404);
        res.end();
        return;
    }
    const size = statSync(file).size;
    const part = /^bytes=(\d+)-(\d*)$/u.exec(range);
    const start = part ? Number(part[1]) : 0;
    const end = part?.[2] ? Number(part[2]) : size - 1;
    done(part ? 206 : 200);
    res.writeHead(part ? 206 : 200, {
        'content-length': end - start + 1,
        'accept-ranges': 'bytes',
        ...(part ? { 'content-range': `bytes ${start}-${end}/${size}` } : {}),
    });
    if (req.method === 'HEAD') {
        res.end();
        return;
    }
    let sent = 0;
    for await (const chunk of createReadStream(file, { start, end, highWaterMark: 262144 })) {
        const { rate, cutAfter, down } = rules();
        if (down || (cutAfter && file.endsWith('.zip') && sent >= cutAfter)) {
            log(`connection cut after ${sent} bytes of ${basename(file)}`);
            req.socket.destroy();
            return;
        }
        if (res.destroyed) {
            log(`client left after ${sent} bytes of ${basename(file)}`);
            return;
        }
        sent += chunk.length;
        if (!res.write(chunk)) {
            await new Promise((r) => {
                const go = () => {
                    res.off('drain', go);
                    res.off('close', go);
                    r();
                };
                res.on('drain', go);
                res.on('close', go);
            });
        }
        if (rate) {
            await new Promise((r) => setTimeout(r, (chunk.length / rate) * 1000));
        }
    }
    log(`sent ${sent} bytes of ${basename(file)}`);
    res.end();
});
server.on('tlsClientError', (e) => log(`TLS ${e.message}`));
server.listen(Number(port), '127.0.0.1', () => log('listening'));
