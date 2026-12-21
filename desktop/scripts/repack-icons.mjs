#!/usr/bin/env node
// Lossless repack of the PNGs in icon.png and icon.icns files. Only the pixel
// compression changes: every other chunk, ICNS entry and size stays as it was.
import { readFileSync, writeFileSync } from 'node:fs';
import { constants, crc32, deflateSync, inflateSync } from 'node:zlib';

const signature = Buffer.from('89504e470d0a1a0a', 'hex');
const isPng = (data) => data.subarray(0, 8).equals(signature);

function chunk(type, data) {
    const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(crc32(body), body.length + 4);
    return out;
}

function paeth(a, b, c) {
    const pa = Math.abs(b - c);
    const pb = Math.abs(a - c);
    const pc = Math.abs(a + b - 2 * c);
    if (pa <= pb && pa <= pc) {
        return a;
    }
    return pb <= pc ? b : c;
}

const predictors = [() => 0, (a) => a, (a, b) => b, (a, b) => (a + b) >> 1, paeth];

// PNG filters predict each byte from its left (a), upper (b) and upper-left (c) neighbour.
function transform(rows, stride, bpp, type, sign) {
    const out = Buffer.alloc(rows.length);
    const source = sign < 0 ? rows : out;
    for (let y = 0; y < rows.length / stride; y++) {
        for (let x = 0; x < stride; x++) {
            const i = y * stride + x;
            const a = x < bpp ? 0 : source[i - bpp];
            const b = y ? source[i - stride] : 0;
            const c = y && x >= bpp ? source[i - stride - bpp] : 0;
            out[i] = rows[i] + sign * predictors[type[y]](a, b, c);
        }
    }
    return out;
}

function repackPng(png) {
    const chunks = [];
    for (let at = 8; at < png.length; at += png.readUInt32BE(at) + 12) {
        const data = png.subarray(at + 8, at + 8 + png.readUInt32BE(at));
        chunks.push({ type: png.toString('latin1', at + 4, at + 8), data });
    }
    const header = chunks[0].data;
    // 8-bit, non-interlaced RGB and RGBA are all the icon tools emit.
    const bpp = { 2: 3, 6: 4 }[header[9]];
    if (header[8] !== 8 || !bpp || header[12] !== 0) {
        throw new Error('Unsupported icon PNG layout');
    }
    const stride = header.readUInt32BE(0) * bpp;
    const height = header.readUInt32BE(4);
    const packed = Buffer.concat(chunks.filter(({ type }) => type === 'IDAT').map(({ data }) => data));
    const filtered = inflateSync(packed);
    const types = Buffer.alloc(height);
    const rows = Buffer.alloc(stride * height);
    for (let y = 0; y < height; y++) {
        types[y] = filtered[y * (stride + 1)];
        filtered.copy(rows, y * stride, y * (stride + 1) + 1, (y + 1) * (stride + 1));
    }
    const pixels = transform(rows, stride, bpp, types, 1);

    // Try each filter for the whole image, then the usual per-row minimum-sum choice.
    const candidates = predictors.map((_, type) => {
        const rowTypes = Buffer.alloc(height, type);
        return { rowTypes, data: transform(pixels, stride, bpp, rowTypes, -1) };
    });
    const mixed = { rowTypes: Buffer.alloc(height), data: Buffer.alloc(rows.length) };
    for (let y = 0; y < height; y++) {
        const scores = candidates.map(({ data }) =>
            data.subarray(y * stride, (y + 1) * stride).reduce((sum, v) => sum + Math.min(v, 256 - v), 0),
        );
        const best = scores.indexOf(Math.min(...scores));
        mixed.rowTypes[y] = best;
        candidates[best].data.copy(mixed.data, y * stride, y * stride, (y + 1) * stride);
    }
    let smallest = packed;
    for (const { rowTypes, data } of [...candidates, mixed]) {
        const stream = Buffer.alloc((stride + 1) * height);
        for (let y = 0; y < height; y++) {
            stream[y * (stride + 1)] = rowTypes[y];
            data.copy(stream, y * (stride + 1) + 1, y * stride, (y + 1) * stride);
        }
        for (const strategy of [constants.Z_DEFAULT_STRATEGY, constants.Z_FILTERED]) {
            const attempt = deflateSync(stream, { level: 9, memLevel: 9, strategy });
            if (attempt.length < smallest.length) {
                smallest = attempt;
            }
        }
    }
    const first = chunks.findIndex(({ type }) => type === 'IDAT');
    const kept = chunks.filter(({ type }) => type !== 'IDAT');
    kept.splice(first, 0, { type: 'IDAT', data: smallest });
    const result = Buffer.concat([signature, ...kept.map(({ type, data }) => chunk(type, data))]);
    return result.length < png.length ? result : png;
}

function repackIcns(icns) {
    const entries = [];
    for (let at = 8; at < icns.length; at += icns.readUInt32BE(at + 4)) {
        const data = icns.subarray(at + 8, at + icns.readUInt32BE(at + 4));
        const next = isPng(data) ? repackPng(data) : data;
        const head = Buffer.from(icns.subarray(at, at + 8));
        head.writeUInt32BE(next.length + 8, 4);
        entries.push(head, next);
    }
    const header = Buffer.from(icns.subarray(0, 8));
    header.writeUInt32BE(8 + entries.reduce((sum, part) => sum + part.length, 0), 4);
    return Buffer.concat([header, ...entries]);
}

for (const file of process.argv.slice(2)) {
    const input = readFileSync(file);
    writeFileSync(file, isPng(input) ? repackPng(input) : repackIcns(input));
}
