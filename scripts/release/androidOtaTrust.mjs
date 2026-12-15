import { createPublicKey } from 'node:crypto';

const keyPattern = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/u;
const Ed25519Spki = Buffer.from('302a300506032b6570032100', 'hex');

/** @param {string} pins @returns {Map<string, import('node:crypto').KeyObject>} */
export function parseAndroidOtaTrust(pins) {
    /** @type {Map<string, import('node:crypto').KeyObject>} */
    const trust = new Map();
    for (const entry of pins.split(',').filter(Boolean)) {
        const [id, b64, extra] = entry.split(':');
        const raw = Buffer.from(b64 ?? '', 'base64');
        if (!id || !keyPattern.test(id) || extra !== undefined || raw.length !== 32 || raw.toString('base64') !== b64 || trust.has(id)) {
            throw new Error('Invalid or duplicate Ed25519 OTA public-key pin');
        }
        trust.set(id, createPublicKey({ key: Buffer.concat([Ed25519Spki, raw]), type: 'spki', format: 'der' }));
    }
    if (trust.size === 0 || trust.size > 2) {
        throw new Error('Exactly one or two trusted Android OTA public keys must be pinned');
    }
    return trust;
}
