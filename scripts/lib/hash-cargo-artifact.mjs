import { createHash } from 'node:crypto';
import { open } from 'node:fs/promises';

/** @param {string} filePath */
export async function hashCargoArtifact(filePath) {
    // A desktop test executable can be hundreds of MiB. Reuse one buffer
    // per file regardless of its size.
    const hash = createHash('sha256');
    const buffer = Buffer.allocUnsafe(1024 * 1024);
    let byteLength = 0;
    const file = await open(filePath, 'r');
    try {
        for (;;) {
            const { bytesRead } = await file.read(buffer);
            if (bytesRead === 0) {
                return { byteLength, sha256: hash.digest('hex') };
            }
            hash.update(buffer.subarray(0, bytesRead));
            byteLength += bytesRead;
        }
    } finally {
        await file.close();
    }
}
