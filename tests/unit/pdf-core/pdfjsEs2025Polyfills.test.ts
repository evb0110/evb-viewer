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
    it('installs every missing method as a non-enumerable function', () => {
        for (const [owner, name] of POLYFILLED) {
            const descriptor = evaluate<PropertyDescriptor | undefined>(`Object.getOwnPropertyDescriptor(${owner}, '${name}')`);
            expect(typeof descriptor?.value, `${owner}.${name}`).toBe('function');
            expect(String(descriptor?.value)).not.toContain('[native code]');
            expect(descriptor).toMatchObject({writable: true, enumerable: false, configurable: true});
        }
    });

    it('keeps native implementations', () => {
        const realm = createContext({atob, btoa});
        const before = runInContext('Uint8Array.prototype.toHex', realm) as unknown;
        runInContext(`{\n${polyfillSource}}`, realm);
        expect(runInContext('Uint8Array.prototype.toHex', realm)).toBe(before);
    });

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

    it('inserts into Map and WeakMap only when the key is absent', () => {
        expect(
            evaluate(`(() => {
                const map = new Map([['kept', 1]]);
                const calls = [];
                return [
                    map.getOrInsert('kept', 2),
                    map.getOrInsert('added', 3),
                    map.getOrInsertComputed('kept', (key) => calls.push(key)),
                    map.getOrInsertComputed('computed', (key) => { calls.push(key); return key.length; }),
                    [...map],
                    calls,
                ];
            })()`),
        ).toEqual([
            1,
            3,
            1,
            8,
            [
                ['kept', 1],
                ['added', 3],
                ['computed', 8],
            ],
            ['computed'],
        ]);
        expect(
            evaluate(`(() => {
                const key = {};
                const map = new WeakMap();
                return [map.getOrInsertComputed(key, () => 'first'), map.getOrInsert(key, 'second'), map.get(key)];
            })()`),
        ).toEqual(['first', 'first', 'first']);
        expect(evaluate("try { new Map().getOrInsertComputed('key', null); } catch (error) { error.name }")).toBe('TypeError');
    });

    it('sums floating-point numbers with a single correct rounding', () => {
        const sum = (items: number[]) => evaluate<number>('Math.sumPrecise(items)', {items});
        expect(sum([0.1, 0.2, 0.3])).toBe(0.6);
        expect(sum([1, 1e100, 1, -1e100])).toBe(2);
        expect(sum([2 ** 53, -0.5, -(2 ** -54)])).toBe(2 ** 53 - 1);
        expect(sum([2 ** 53, 1, 2 ** -100])).toBe(2 ** 53 + 2);
        expect(sum([2 ** 53 + 10, 1, 2 ** -100])).toBe(2 ** 53 + 12);
        expect(sum([2 ** 53 - 4, 0.5, 2 ** -54])).toBe(2 ** 53 - 3);
        expect(sum([3, 5, 8])).toBe(16);
        expect(Object.is(sum([]), -0)).toBe(true);
        expect(Object.is(sum([-0, -0]), -0)).toBe(true);
        expect(Object.is(sum([-0, 0]), 0)).toBe(true);
        expect(Object.is(sum([1, -1]), 0)).toBe(true);
        expect(sum([Infinity, 1])).toBe(Infinity);
        expect(sum([Infinity, -Infinity])).toBeNaN();
        expect(sum([NaN, 1])).toBeNaN();
        expect(evaluate("try { Math.sumPrecise([1, '2']); } catch (error) { error.name }")).toBe('TypeError');
    });

    it('escapes regular expression source like the native RegExp.escape', () => {
        for (const text of ['', 'abc', '9lives', '_x', 'a.b*c?(d)[e]{f}|g/h\\i^$', ',-=<>#&!%:;@~\'`"', ' \t\n\v\f\r  ﻿', 'é😀\ud800x']) {
            expect(evaluate('RegExp.escape(text)', {text})).toBe(RegExp.escape(text));
        }
        expect(evaluate("new RegExp(RegExp.escape('1+1=2?')).test('1+1=2?')")).toBe(true);
        expect(evaluate('try { RegExp.escape(1); } catch (error) { error.name }')).toBe('TypeError');
    });
});
