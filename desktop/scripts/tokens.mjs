#!/usr/bin/env node
// Generates desktop/crates/evb-ui/src/tokens.rs from Stable's design tokens in
// app/assets/css/main.css (its :root and .dark blocks).
// node desktop/scripts/tokens.mjs [--check]
// Colours are resolved to sRGB: oklch and color-mix (oklab or srgb, with
// premultiplied alpha) are evaluated as the browser does. Lengths are pixels
// at Stable's 16 px root, before the UI scale.
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
export const CSS_PATH = path.join(root, 'app/assets/css/main.css');
export const TOKENS_PATH = path.join(root, 'desktop/crates/evb-ui/src/tokens.rs');
const ROOT_FONT_PX = 16;
const PREFIX = '--app-';

/** @typedef {[number, number, number, number]} TColor */
/** @typedef {{ x: number, y: number, blur: number, spread: number, color: TColor }} TShadow */
/**
 * @typedef {{ kind: 'color', value: TColor }
 *   | { kind: 'shadow', value: TShadow[] }
 *   | { kind: 'length', value: number }
 *   | { kind: 'number', value: number }
 *   | { kind: 'duration', value: number }
 *   | { kind: 'easing', value: number[] }
 *   | { kind: 'fonts', value: string[] }} TToken
 */

/** @param {string} css @param {string} selector */
function blocks(css, selector) {
    const out = [];
    const pattern = new RegExp(`^${selector.replace('.', '\\.')}\\s*\\{`, 'gmu');
    for (const match of css.matchAll(pattern)) {
        let depth = 1;
        let index = (match.index ?? 0) + match[0].length;
        const start = index;
        while (depth > 0) {
            const char = css[index];
            if (char === undefined) {
                throw new Error(`Unterminated ${selector} block`);
            }
            depth += char === '{' ? 1 : char === '}' ? -1 : 0;
            index += 1;
        }
        out.push(css.slice(start, index - 1));
    }
    return out;
}

/** @param {string} text @returns {[string, string][]} */
function declarations(text) {
    const clean = text.replaceAll(/\/\*[\s\S]*?\*\//gu, '');
    return [...clean.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/gu)].map((match) => [
        match[1] ?? '',
        (match[2] ?? '').split(/\s+/u).join(' ').trim(),
    ]);
}

/** @param {string} css */
export function readModes(css) {
    /** @type {Map<string, string>} */
    const light = new Map();
    for (const block of blocks(css, ':root')) {
        for (const [name, value] of declarations(block)) {
            light.set(name, value);
        }
    }
    const dark = new Map(light);
    for (const block of blocks(css, '.dark')) {
        for (const [name, value] of declarations(block)) {
            if (!light.has(name)) {
                throw new Error(`${name} is set only in dark mode`);
            }
            dark.set(name, value);
        }
    }
    return { light, dark };
}

/** Split at top-level separators. @param {string} text @param {string} separator */
function splitTop(text, separator) {
    const parts = [];
    let depth = 0;
    let current = '';
    for (const char of text) {
        if (depth === 0 && (separator === ' ' ? /\s/u.test(char) : char === separator)) {
            if (current.trim()) {
                parts.push(current.trim());
            }
            current = '';
            continue;
        }
        depth += char === '(' ? 1 : char === ')' ? -1 : 0;
        current += char;
    }
    if (current.trim()) {
        parts.push(current.trim());
    }
    return parts;
}

/** Expand every var() reference. Unknown names without a fallback stay unresolved (null). @param {Map<string, string>} env @param {string} value @param {string[]} [seen] @returns {string | null} */
function expand(env, value, seen = []) {
    let out = '';
    let index = 0;
    while (index < value.length) {
        const start = value.indexOf('var(', index);
        if (start < 0) {
            out += value.slice(index);
            break;
        }
        out += value.slice(index, start);
        let depth = 1;
        let end = start + 4;
        while (depth > 0 && end < value.length) {
            depth += value[end] === '(' ? 1 : value[end] === ')' ? -1 : 0;
            end += 1;
        }
        const [name = '', ...rest] = splitTop(value.slice(start + 4, end - 1), ',');
        const fallback = rest.length > 0 ? rest.join(', ') : null;
        const own = env.get(name);
        const replacement =
            own !== undefined && !seen.includes(name)
                ? expand(env, own, [...seen, name])
                : fallback === null
                  ? null
                  : expand(env, fallback, seen);
        if (replacement === null) {
            return null;
        }
        out += replacement;
        index = end;
    }
    return out;
}

/** @param {number} c */
const toLinear = (c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
/** @param {number} c */
const fromLinear = (c) => {
    const clamped = Math.max(0, Math.min(1, c));
    return clamped <= 0.0031308 ? 12.92 * clamped : 1.055 * clamped ** (1 / 2.4) - 0.055;
};

/** @typedef {[number, number, number]} TVec */

/** @param {TVec} rgb @returns {TVec} */
function rgbToOklab([r, g, b]) {
    const [lr, lg, lb] = [toLinear(r), toLinear(g), toLinear(b)];
    const l = Math.cbrt(0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb);
    const m = Math.cbrt(0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb);
    const s = Math.cbrt(0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb);
    return [
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    ];
}

/** @param {TVec} lab @returns {TVec} */
function oklabToRgb([L, a, b]) {
    const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
    const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
    const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
    return [
        fromLinear(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
        fromLinear(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
        fromLinear(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
    ];
}

/** @param {TVec} vec @returns {TVec} */
const identity = (vec) => vec;

/** @param {string} text */
function alpha(text) {
    return text.endsWith('%') ? Number(text.slice(0, -1)) / 100 : Number(text);
}

/** @param {string} input @returns {TColor | null} */
export function parseColor(input) {
    const value = input.trim();
    const named = /** @type {Record<string, TColor>} */ ({
        transparent: [0, 0, 0, 0],
        white: [1, 1, 1, 1],
        black: [0, 0, 0, 1],
    })[value];
    if (named) {
        return named;
    }
    let match = /^#([0-9a-f]{3,8})$/iu.exec(value);
    if (match) {
        const short = match[1] ?? '';
        const digits = short.length <= 4 ? [...short].map((c) => c + c).join('') : short;
        /** @param {number} index */
        const channel = (index) => Number.parseInt(digits.slice(index * 2, index * 2 + 2), 16) / 255;
        return [channel(0), channel(1), channel(2), digits.length === 8 ? channel(3) : 1];
    }
    match = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)\s*(?:[,/]\s*([\d.]+%?))?\s*\)$/u.exec(value);
    if (match) {
        return [Number(match[1]) / 255, Number(match[2]) / 255, Number(match[3]) / 255, match[4] ? alpha(match[4]) : 1];
    }
    match = /^oklch\(([\d.]+)%\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+%?))?\)$/u.exec(value);
    if (match) {
        const [L, C, H] = [Number(match[1]) / 100, Number(match[2]), (Number(match[3]) * Math.PI) / 180];
        const [r, g, b] = oklabToRgb([L, C * Math.cos(H), C * Math.sin(H)]);
        return [r, g, b, match[4] ? alpha(match[4]) : 1];
    }
    match = /^color-mix\(in (oklab|srgb),(.*)\)$/u.exec(value);
    if (!match) {
        return null;
    }
    const oklab = match[1] === 'oklab';
    const items = splitTop(match[2] ?? '', ',').map((arg) => {
        const weighted = /^(.*?)\s+([\d.]+)%$/u.exec(arg);
        return weighted ? { color: parseColor(weighted[1] ?? ''), weight: Number(weighted[2]) } : { color: parseColor(arg), weight: null };
    });
    const [first, second] = items;
    if (items.length !== 2 || !first?.color || !second?.color) {
        return null;
    }
    // CSS color-mix(): a missing percentage completes the other to 100%;
    // a sum under 100% scales the result's alpha.
    const p1 = first.weight ?? (second.weight === null ? 50 : 100 - second.weight);
    const p2 = second.weight ?? 100 - p1;
    const total = p1 + p2;
    const [w1, w2] = [p1 / total, p2 / total];
    const [c1, c2] = [first.color, second.color];
    const mixedAlpha = c1[3] * w1 + c2[3] * w2;
    if (mixedAlpha === 0) {
        return [0, 0, 0, 0];
    }
    const [convert, back] = oklab ? [rgbToOklab, oklabToRgb] : [identity, identity];
    const x1 = convert([c1[0], c1[1], c1[2]]);
    const x2 = convert([c2[0], c2[1], c2[2]]);
    /** @param {0 | 1 | 2} i */
    const mix = (i) => (x1[i] * c1[3] * w1 + x2[i] * c2[3] * w2) / mixedAlpha;
    const [r, g, b] = back([mix(0), mix(1), mix(2)]);
    return [r, g, b, mixedAlpha * (Math.min(total, 100) / 100)];
}

/** Evaluate a px/rem/unitless expression: calc(), min(), max(), clamp(). @param {string} input @returns {{ value: number, unit: 'px' | '' } | null} */
function evaluate(input) {
    const tokens = input.match(/-?\d*\.?\d+(?:px|rem)?|[a-z-]+\(|[()+*/,-]|\S+/gu) ?? [];
    let position = 0;
    /** @returns {{ value: number, unit: 'px' | '' } | null} */
    const primary = () => {
        const token = tokens[position++];
        if (token === undefined) {
            return null;
        }
        if (token === '(' || token === 'calc(') {
            const inner = sum();
            return tokens[position++] === ')' ? inner : null;
        }
        if (token === 'min(' || token === 'max(' || token === 'clamp(') {
            const args = [];
            for (;;) {
                const arg = sum();
                if (!arg) {
                    return null;
                }
                args.push(arg);
                const next = tokens[position++];
                if (next === ')') {
                    break;
                }
                if (next !== ',') {
                    return null;
                }
            }
            const units = new Set(args.map((arg) => arg.unit));
            const [unit] = units;
            if (unit === undefined || units.size !== 1) {
                return null;
            }
            const values = args.map((arg) => arg.value);
            const [low = Number.NaN, preferred = Number.NaN, high = Number.NaN] = values;
            const value =
                token === 'min('
                    ? Math.min(...values)
                    : token === 'max('
                      ? Math.max(...values)
                      : values.length === 3
                        ? Math.max(low, Math.min(preferred, high))
                        : Number.NaN;
            return Number.isNaN(value) ? null : { value, unit };
        }
        const number = /^(-?\d*\.?\d+)(px|rem)?$/u.exec(token);
        if (!number) {
            return null;
        }
        const scale = number[2] === 'rem' ? ROOT_FONT_PX : 1;
        return { value: Number(number[1]) * scale, unit: number[2] ? 'px' : '' };
    };
    /** @returns {{ value: number, unit: 'px' | '' } | null} */
    const product = () => {
        let left = primary();
        while (left && (tokens[position] === '*' || tokens[position] === '/')) {
            const operator = tokens[position++];
            const right = primary();
            if (!right || (operator === '/' && right.unit) || (left.unit && right.unit)) {
                return null;
            }
            left = { value: operator === '*' ? left.value * right.value : left.value / right.value, unit: left.unit || right.unit };
        }
        return left;
    };
    /** @returns {{ value: number, unit: 'px' | '' } | null} */
    const sum = () => {
        let left = product();
        while (left && (tokens[position] === '+' || tokens[position] === '-')) {
            const operator = tokens[position++];
            const right = product();
            if (!right || right.unit !== left.unit) {
                return null;
            }
            left = { value: operator === '+' ? left.value + right.value : left.value - right.value, unit: left.unit };
        }
        return left;
    };
    const result = sum();
    return result && position === tokens.length ? result : null;
}

/** @param {string} value @returns {TShadow[] | null} */
function parseShadows(value) {
    const shadows = [];
    for (const layer of splitTop(value, ',')) {
        const parts = splitTop(layer, ' ');
        const color = parseColor(parts.pop() ?? '');
        const lengths = parts.map((part) => evaluate(part));
        if (
            !color ||
            lengths.length < 2 ||
            lengths.length > 4 ||
            lengths.some((length) => !length || (length.unit !== 'px' && length.value !== 0))
        ) {
            return null;
        }
        const [x = 0, y = 0, blur = 0, spread = 0] = lengths.map((length) => length?.value ?? 0);
        shadows.push({ x, y, blur, spread, color });
    }
    return shadows;
}

/** @param {string} name @param {string} value @returns {TToken | null} */
function classify(name, value) {
    const color = parseColor(value);
    if (color) {
        return { kind: 'color', value: color };
    }
    const shadows = /\d(?:px)?\s/u.test(value) ? parseShadows(value) : null;
    if (shadows) {
        return { kind: 'shadow', value: shadows };
    }
    if (name.startsWith(`${PREFIX}font-`) && !/^--app-font-(?:size|weight)-/u.test(name)) {
        return { kind: 'fonts', value: splitTop(value, ',').map((family) => family.replaceAll(/^'|'$/gu, '')) };
    }
    const easing = /^cubic-bezier\(([^)]*)\)$/u.exec(value);
    if (easing) {
        return { kind: 'easing', value: (easing[1] ?? '').split(',').map(Number) };
    }
    const duration = /^(\d*\.?\d+)(ms|s)(?: ease)?$/u.exec(value);
    if (duration) {
        return { kind: 'duration', value: Number(duration[1]) * (duration[2] === 's' ? 1000 : 1) };
    }
    const length = evaluate(value);
    if (length) {
        return { kind: length.unit === 'px' ? 'length' : 'number', value: length.value };
    }
    return null;
}

/** @param {string} css @returns {{ name: string, light: TToken, dark: TToken }[]} */
export function resolveTokens(css) {
    const { light, dark } = readModes(css);
    const tokens = [];
    for (const name of light.keys()) {
        if (!name.startsWith(PREFIX) || name.startsWith(`${PREFIX}editor-sash-`)) {
            continue;
        }
        const [lightValue, darkValue] = [expand(light, light.get(name) ?? ''), expand(dark, dark.get(name) ?? '')];
        const [lightToken, darkToken] = [lightValue && classify(name, lightValue), darkValue && classify(name, darkValue)];
        if (!lightToken || !darkToken) {
            continue;
        }
        if (lightToken.kind !== darkToken.kind) {
            throw new Error(`${name} changes kind between light (${lightToken.kind}) and dark (${darkToken.kind})`);
        }
        tokens.push({ name, light: lightToken, dark: darkToken });
    }
    return tokens;
}

/** @param {TColor} color */
export function hex(color) {
    return `0x${color
        .map((channel) =>
            Math.round(Math.max(0, Math.min(1, channel)) * 255)
                .toString(16)
                .padStart(2, '0'),
        )
        .join('')}`;
}

/** @param {number} value */
function float(value) {
    const rounded = Number(value.toFixed(4));
    return Number.isInteger(rounded) ? `${rounded}.0` : String(rounded);
}

/** @param {string} name */
const field = (name) => name.slice(PREFIX.length).replaceAll('-', '_');
/** @param {string} name */
const constant = (name) => field(name).toUpperCase();

/** @param {TToken} token */
function literal(token) {
    switch (token.kind) {
        case 'color':
            return hex(token.value);
        case 'shadow':
            return token.value.length === 0 ? '&[]' : null;
        case 'length':
        case 'number':
        case 'duration':
            return float(token.value);
        case 'easing':
            return `[${token.value.map(float).join(', ')}]`;
        case 'fonts':
            return null;
    }
}

/** @param {TToken} token @param {boolean} [constant] */
function rustType(token, constant = false) {
    const life = constant ? '' : "'static ";
    switch (token.kind) {
        case 'color':
            return 'u32';
        case 'shadow':
            return `&${life}[Shadow]`;
        case 'easing':
            return '[f32; 4]';
        case 'fonts':
            return `&${life}[&${life}str]`;
        case 'length':
        case 'number':
        case 'duration':
            return 'f32';
    }
}

/** @param {string} indent @param {string} name @param {TToken} token @param {string} terminator */
function assignment(indent, name, token, terminator) {
    if (token.kind === 'shadow' && token.value.length > 0) {
        const calls = token.value.map(
            (shadow) => `shadow(${[shadow.x, shadow.y, shadow.blur, shadow.spread].map(float).join(', ')}, ${hex(shadow.color)})`,
        );
        // rustfmt keeps a short single-layer array on one line.
        const [only = ''] = calls;
        const inline = `${indent}${name}&[${only}]${terminator}`;
        if (calls.length === 1 && only.length + 3 <= 60 && inline.length <= 100) {
            return [inline];
        }
        return [`${indent}${name}&[`, ...calls.map((call) => `${indent}    ${call},`), `${indent}]${terminator}`];
    }
    if (token.kind === 'fonts') {
        const families = token.value.map((family) => `${indent}    ${JSON.stringify(family)},`);
        return [`${indent}${name}&[`, ...families, `${indent}]${terminator}`];
    }
    return [`${indent}${name}${literal(token)}${terminator}`];
}

/** @param {TToken} a @param {TToken} b */
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/** @param {string} css */
export function renderTokens(css) {
    const tokens = resolveTokens(css);
    // Colours and shadows always switch with the theme; anything else only
    // when Stable gives it a dark value of its own.
    const themed = tokens.filter(
        (token) => token.light.kind === 'color' || token.light.kind === 'shadow' || !same(token.light, token.dark),
    );
    const fixed = tokens.filter((token) => !themed.includes(token));
    const lines = [
        '// @generated by desktop/scripts/tokens.mjs from app/assets/css/main.css.',
        '// Do not edit: change the CSS and run `node desktop/scripts/tokens.mjs`.',
        "//! Stable's design tokens. Colours are 0xRRGGBBAA in sRGB; lengths are",
        '//! pixels at the 16 px root, before the UI scale; durations are milliseconds.',
        '#![allow(dead_code, clippy::excessive_precision)]',
        '',
        '#[derive(Clone, Copy, Debug, PartialEq)]',
        'pub struct Shadow {',
        '    pub x: f32,',
        '    pub y: f32,',
        '    pub blur: f32,',
        '    pub spread: f32,',
        '    pub color: u32,',
        '}',
        '',
        'const fn shadow(x: f32, y: f32, blur: f32, spread: f32, color: u32) -> Shadow {',
        '    Shadow {',
        '        x,',
        '        y,',
        '        blur,',
        '        spread,',
        '        color,',
        '    }',
        '}',
        '',
        '/// The tokens that differ between light and dark.',
        '#[derive(Clone, Copy, Debug, PartialEq)]',
        'pub struct Palette {',
        ...themed.map((token) => `    pub ${field(token.name)}: ${rustType(token.light)},`),
        '}',
    ];
    for (const [mode, name] of /** @type {const} */ ([
        ['light', 'LIGHT'],
        ['dark', 'DARK'],
    ])) {
        lines.push('', `pub const ${name}: Palette = Palette {`);
        for (const token of themed) {
            lines.push(...assignment('    ', `${field(token.name)}: `, token[mode], ','));
        }
        lines.push('};');
    }
    if (fixed.length > 0) {
        lines.push('');
    }
    for (const token of fixed) {
        lines.push(...assignment('', `pub const ${constant(token.name)}: ${rustType(token.light, true)} = `, token.light, ';'));
    }
    return `${lines.join('\n')}\n`;
}

if (import.meta.main) {
    const check = process.argv.includes('--check');
    const output = renderTokens(readFileSync(CSS_PATH, 'utf8'));
    if (check) {
        if (readFileSync(TOKENS_PATH, 'utf8') !== output) {
            console.error('desktop/crates/evb-ui/src/tokens.rs differs from app/assets/css/main.css; run node desktop/scripts/tokens.mjs');
            process.exit(1);
        }
    } else {
        writeFileSync(TOKENS_PATH, output);
    }
}
