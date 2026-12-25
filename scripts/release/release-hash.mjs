import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';

/** @param {string} filePath @param {'sha256' | 'sha512'} [algorithm] @param {'hex' | 'base64'} [encoding] @returns {Promise<string>} */
export async function hashFile(filePath, algorithm = 'sha256', encoding = 'hex') {
    const hash = createHash(algorithm);
    for await (const chunk of createReadStream(filePath)) {
        hash.update(chunk);
    }
    return hash.digest(encoding);
}
