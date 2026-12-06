import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {createContext, runInContext} from 'node:vm';
import {transform} from 'esbuild';
import {describe, expect, it} from 'vitest';

const POLYFILLED = [
    ['Uint8Array.prototype', 'toHex'],
    ['Uint8Array.prototype', 'toBase64'],
    ['Uint8Array', 'fromBase64'],
    ['Map.prototype', 'getOrInsert'],
    ['Map.prototype', 'getOrInsertComputed'],
    ['WeakMap.prototype', 'getOrInsert'],
    ['WeakMap.prototype', 'getOrInsertComputed'],
    ['Math', 'sumPrecise'],
    ['RegExp', 'escape'],
] as const;

const {code: polyfillSource} = await transform(
    await readFile(resolve(process.cwd(), 'packages/pdf-core/pdfjsEs2025Polyfills.ts'), 'utf8'),
    {
        format: 'esm',
        loader: 'ts',
    },
);

// A fresh realm stands in for Chrome 128: the polyfilled built-ins are
// removed before the polyfill runs, and the test process globals stay intact.
function createChrome128Realm() {
    const realm = createContext({atob, btoa});
    for (const [owner, name] of POLYFILLED) {
        runInContext(`delete ${owner}.${name};`, realm);
    }
    runInContext(`{\n${polyfillSource}}`, realm);
    return <T>(expression: string, inputs: Record<string, unknown> = {}): T => {
        Object.assign(realm, inputs);
        return runInContext(expression, realm) as T;
    };
}

const evaluate = createChrome128Realm();

function randomBytes(length: number) {
    return Uint8Array.from({length}, (_, index) => (index * 151 + length * 7) & 0xff);
}

describe('pdfjsEs2025Polyfills', () => {
    it('encodes and decodes bytes like the native Uint8Array base64 and hex methods', () => {
        for (const length of [0, 1, 2, 3, 4, 5, 31, 0x8001, 70_000]) {
            const bytes = randomBytes(length);
            const input = {input: [...bytes]};
            expect(evaluate('new Uint8Array(input).toHex()', input)).toBe(bytes.toHex());
            expect(evaluate('new Uint8Array(input).toBase64()', input)).toBe(bytes.toBase64());
            const urlOptions = {alphabet: 'base64url', omitPadding: true} as const;
            expect(evaluate(`new Uint8Array(input).toBase64(${JSON.stringify(urlOptions)})`, input)).toBe(bytes.toBase64(urlOptions));
            const decoded = evaluate<Uint8Array>('Uint8Array.fromBase64(text)', {text: bytes.toBase64()});
            expect([...decoded]).toEqual([...bytes]);
            const decodedUrl = evaluate<Uint8Array>("Uint8Array.fromBase64(text, {alphabet: 'base64url'})", {
                text: bytes.toBase64(urlOptions),
            });
            expect([...decodedUrl]).toEqual([...bytes]);
        }
        for (const text of ['SGVsbG8', ' SGVs\nbG8= ', 'SGVsbG8=']) {
            expect([...evaluate<Uint8Array>('Uint8Array.fromBase64(text)', {text})]).toEqual([...Uint8Array.fromBase64(text)]);
        }
        for (const [text, alphabet] of [
            ['SGVsbG8*', 'base64'],
            ['S', 'base64'],
            ['SG=', 'base64'],
            ['-_8=', 'base64'],
            ['+/8=', 'base64url'],
        ] as const) {
            expect(() => Uint8Array.fromBase64(text, {alphabet})).toThrow(SyntaxError);
            expect(evaluate('try { Uint8Array.fromBase64(text, {alphabet}); } catch (error) { error.name }', {text, alphabet})).toBe(
                'SyntaxError',
            );
        }
        expect(evaluate('try { Uint8Array.fromBase64(1); } catch (error) { error.name }')).toBe('TypeError');
    });
});
