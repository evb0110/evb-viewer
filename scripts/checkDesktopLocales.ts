import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { isRecord } from '../packages/contracts/runtimeGuards.ts';
import { isPluralMessage } from '../packages/i18n-core/messageFormat.ts';

interface IToken {
    value: string;
    line: number;
    string?: boolean;
}
const TEST_FILE = /(?:^|\/)(?:tests(?:\/|\.rs$)|[^/]+_tests?\.rs$|test\.rs$)/u;
const RUST_TEST_ATTR = /^(?:cfg\((?:test|all\(.*\btest\b.*\))\)|(?:[A-Za-z_][A-Za-z0-9_]*::)*test(?:\(|$))/u;

export function isRustTestFile(file: string): boolean {
    return TEST_FILE.test(file);
}
const DIAGNOSTIC = /(?:^|\/)probe\.rs$/u;
// These owners also contain dotted MCP action IDs, not catalogue key tables.
const TECHNICAL_KEYS = /(?:^|\/)(?:assistant\/(?:mcp\/|bridge\.rs$|workspace\.rs$)|viewport\/agent(?:\/|\.rs$))/u;
const FILE_EXTENSION = /\.(?:json|asar|pdf|djvu?|png|jpe?g|webp|tiff?|gif|bmp|txt|docx|exe|dll)$/iu;
const DOTTED = /^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+$/u;
const KEY_CALLS = new Set([
    'text',
    'count',
    't',
    'feedback_key',
    'feedback_key_with_detail',
    'feedback_error',
    'notice',
    'persistent_notice',
    'show_error',
    'show_error_in',
    'show_error_with_reason',
    'size_refusal',
]);
const OVERLOADED_KEYS = new Set(['text', 'count', 't']);
const WIDGET_CALLS = new Set([
    'child',
    'label',
    'tooltip',
    'title',
    'placeholder',
    'description',
    'body_description',
    'title_meta',
    'close_label',
]);
const NOTICE_VARIANTS = new Set(['Key', 'Limit', 'Count', 'CountTotal', 'FileName']);
const WORDS_ALLOWED =
    /^(?:EVB Viewer(?: Next)?|EVB|PDFs?|DJVU|DjVu|OCR|MCP|GPUI|JPEG|JPG|PNG|WebP|TIFF?|GIF|BMP|DOCX|SVG|RGB|RGBA|sRGB|CMYK|CPU|GPU|RAM|DPI|MiB|GiB|KB|MB|GB|B|mm|cm|in|pt|px|ms|s|Ctrl|Shift|Alt|Cmd|Enter|Escape|Tab|Space|Backspace|Delete|Home|End|PageUp|PageDown|F(?:[1-9]|1[0-2]))$/u;

function tokens(source: string): IToken[] {
    const out: IToken[] = [];
    let i = 0;
    let line = 1;
    const consume = (end: number) => {
        line += (source.slice(i, end).match(/\n/gu) ?? []).length;
        i = end;
    };
    while (i < source.length) {
        const at = line;
        const rest = source.slice(i);
        const whitespace = /^\s+/u.exec(rest);
        if (whitespace) {
            consume(i + whitespace[0].length);
            continue;
        }
        if (rest.startsWith('//')) {
            const end = source.indexOf('\n', i + 2);
            consume(end < 0 ? source.length : end);
            continue;
        }
        if (rest.startsWith('/*')) {
            let end = i + 2;
            let depth = 1;
            while (end < source.length && depth > 0) {
                if (source.startsWith('/*', end)) {
                    depth++;
                    end += 2;
                } else if (source.startsWith('*/', end)) {
                    depth--;
                    end += 2;
                } else {
                    end++;
                }
            }
            consume(end);
            continue;
        }
        const raw = /^(b?r)(#*)"/u.exec(rest);
        if (raw) {
            const start = i + raw[0].length;
            const close = '"' + raw[2];
            const found = source.indexOf(close, start);
            const end = found < 0 ? source.length : found;
            if (raw[1] === 'r') {
                out.push({ value: source.slice(start, end), line: at, string: true });
            }
            consume(found < 0 ? end : end + close.length);
            continue;
        }
        if (rest[0] === '"' || rest.startsWith('b"')) {
            const byte = rest[0] === 'b';
            const start = i + (byte ? 2 : 1);
            let end = start;
            while (end < source.length && source[end] !== '"') {
                end += source[end] === '\\' ? 2 : 1;
            }
            if (!byte) {
                out.push({ value: source.slice(start, end), line: at, string: true });
            }
            consume(Math.min(source.length, end + 1));
            continue;
        }
        const char = /^(?:b)?'(?:\\(?:u\{[0-9A-Fa-f_]+\}|x[0-9A-Fa-f]{2}|[^\n])|[^'\\\n])'/u.exec(rest);
        if (char) {
            consume(i + char[0].length);
            continue;
        }
        const word = /^[A-Za-z_][A-Za-z0-9_]*/u.exec(rest);
        const value = word?.[0] ?? (rest.startsWith('::') || rest.startsWith('=>') ? rest.slice(0, 2) : rest[0]!);
        out.push({ value, line: at });
        consume(i + value.length);
    }
    return out;
}
const CLOSERS = new Map([
    ['(', ')'],
    ['[', ']'],
    ['{', '}'],
]);
function endGroup(items: readonly IToken[], start: number): number {
    const stack: string[] = [];
    for (let i = start; i < items.length; i++) {
        const t = items[i]!;
        if (t.string) {
            continue;
        }
        const close = CLOSERS.get(t.value);
        if (close) {
            stack.push(close);
            continue;
        }
        if (stack.at(-1) === t.value) {
            stack.pop();
            if (stack.length === 0) {
                return i;
            }
        }
    }
    return items.length - 1;
}
function skipRustTestItem(items: readonly IToken[], attrStart: number): number | null {
    if (items[attrStart]?.string || items[attrStart]?.value !== '#' || items[attrStart + 1]?.value !== '[') {
        return null;
    }
    const end = endGroup(items, attrStart + 1);
    const attr = items
        .slice(attrStart + 2, end)
        .map((t) => t.value)
        .join('');
    if (!RUST_TEST_ATTR.test(attr)) {
        return null;
    }
    let i = end + 1;
    while (items[i]?.value === '#' && items[i + 1]?.value === '[') {
        i = endGroup(items, i + 1) + 1;
    }
    const item = items
        .slice(i, i + 12)
        .some(
            (t, j) =>
                !t.string &&
                ['fn', 'mod', 'impl', 'struct', 'enum', 'trait', 'const', 'static', 'type', 'use'].includes(t.value) &&
                !items.slice(i, i + j).some((token) => [':', ',', '{'].includes(token.value)),
        );
    // Consume exact test-only item or field, not the surrounding production block.
    while (i < items.length) {
        const value = items[i]!.value;
        if (value === ';' || (!item && value === ',')) {
            break;
        }
        if (value === '}') {
            i--;
            break;
        }
        if (value === '{') {
            i = endGroup(items, i);
            break;
        }
        if (value === '(' || value === '[') {
            i = endGroup(items, i);
        }
        i++;
    }
    return Math.min(i, items.length - 1);
}

/**
 * 1-based inclusive `[startLine, endLine]` ranges of items annotated with a
 * Rust test attribute (`#[cfg(test)]`, `#[cfg(all(..., test, ...))]`, `#[test]`,
 * `#[gpui::test]`, etc.), parsed with the full Rust tokenizer so strings and
 * comments never confuse brace matching.
 */
export function findRustTestLineRanges(source: string): Array<[number, number]> {
    const items = tokens(source);
    const ranges: Array<[number, number]> = [];
    for (let i = 0; i < items.length; i++) {
        const end = skipRustTestItem(items, i);
        if (end !== null) {
            ranges.push([items[i]!.line, items[end]!.line]);
            i = end;
        }
    }
    return ranges;
}

function production(items: IToken[]): IToken[] {
    const out: IToken[] = [];
    for (let i = 0; i < items.length; i++) {
        if (!items[i]!.string && items[i]!.value === '#' && items[i + 1]?.value === '[') {
            const testEnd = skipRustTestItem(items, i);
            if (testEnd !== null) {
                i = testEnd;
                continue;
            }
            i = endGroup(items, i + 1);
            continue;
        }
        out.push(items[i]!);
    }
    return out;
}
function args(items: readonly IToken[], open: number): IToken[][] {
    const result: IToken[][] = [[]];
    for (let i = open + 1; i < items.length; i++) {
        const t = items[i]!;
        if (!t.string && t.value === ')') {
            break;
        }
        if (!t.string && t.value === ',') {
            result.push([]);
            continue;
        }
        if (!t.string && CLOSERS.has(t.value)) {
            const end = endGroup(items, i);
            result.at(-1)!.push(...items.slice(i, end + 1));
            i = end;
        } else {
            result.at(-1)!.push(t);
        }
    }
    return result;
}
function firstText(arg: readonly IToken[]): IToken | undefined {
    if (arg[0]?.string) {
        return arg[0];
    }
    if (arg[0]?.value === 'Some' && arg[1]?.value === '(') {
        return firstText(arg.slice(2));
    }
    if (arg[0]?.value === 'format' && arg[1]?.value === '!' && arg[2]?.value === '(' && arg[3]?.string) {
        return arg[3];
    }
    return undefined;
}
function literalAllowed(value: string): boolean {
    if (value === 'v{version}') {
        return true;
    } // version number, not prose
    const literal = value
        .trim()
        .replace(/\{[^{}]*\}|\\u\{[0-9A-Fa-f]+\}|\\[nrt]/gu, '')
        .trim();
    const clean = literal.replace(/^[\p{P}\p{S}\s]+|[\p{P}\p{S}\s]+$/gu, '');
    return !/[\p{L}]/u.test(literal) || WORDS_ALLOWED.test(clean) || (FILE_EXTENSION.test(literal) && !literal.includes(' '));
}

function expression(tokens: readonly IToken[]): string {
    return tokens.map((t) => (t.string ? '""' : t.value)).join('');
}
function rawError(tokens: readonly IToken[]): boolean {
    const expr = expression(tokens);
    return /\b(?:error|err|reason)\.(?:message|to_string)\b|\bError::new\(/u.test(expr) || /^(?:Some\()?raw_message\b/u.test(expr);
}
function expressionEnd(items: readonly IToken[], start: number): number {
    let i = start;
    while (i < items.length) {
        const t = items[i]!;
        if (!t.string && [';', '}', ','].includes(t.value)) {
            break;
        }
        if (!t.string && CLOSERS.has(t.value)) {
            i = endGroup(items, i);
        }
        i++;
    }
    return i;
}
interface IBinding {
    raw: boolean;
    literal: IToken[];
}
function localBinding(items: readonly IToken[], start: number): [string, IBinding] | undefined {
    if (['if', 'while', '&'].includes(items[start - 1]?.value ?? '')) {
        return undefined;
    }
    let i = start + 1;
    if (items[i]?.value === 'mut') {
        i++;
    }
    const name = items[i]?.value;
    if (!name || !/^[A-Za-z_][A-Za-z0-9_]*$/u.test(name)) {
        return undefined;
    }
    i++;
    if (items[i]?.value === ':') {
        i++;
        while (i < items.length && !['=', ';', ',', '}'].includes(items[i]!.value)) {
            i++;
        }
    }
    if (items[i]?.value !== '=') {
        return undefined;
    }
    const value = items.slice(i + 1, expressionEnd(items, i + 1));
    return [name, { raw: rawError(value), literal: visibleTexts(value) }];
}
function bareLocal(arg: readonly IToken[]): string | undefined {
    return /^(?:Some\()?&?([A-Za-z_][A-Za-z0-9_]*)(?:\.(?:clone|as_str|as_ref|to_owned|to_string|into)\(\))*\)?$/u.exec(
        expression(arg),
    )?.[1];
}
function terminalText(block: readonly IToken[]): IToken | undefined {
    let last = 0;
    for (let i = 0; i < block.length; i++) {
        const t = block[i]!;
        if (!t.string && CLOSERS.has(t.value)) {
            i = endGroup(block, i);
            continue;
        }
        if (!t.string && t.value === ';') {
            last = i + 1;
        }
    }
    return firstText(block.slice(last));
}
function visibleTexts(arg: readonly IToken[]): IToken[] {
    const direct = firstText(arg);
    if (direct) {
        return [direct];
    }
    if (arg[0]?.value !== 'if' && arg[0]?.value !== 'match') {
        return [];
    }
    const result: IToken[] = [];
    for (let i = 1; i < arg.length; i++) {
        const t = arg[i]!;
        if (t.string || !CLOSERS.has(t.value)) {
            continue;
        }
        const end = endGroup(arg, i);
        if (t.value === '{') {
            const block = arg.slice(i + 1, end);
            if (arg[0]?.value === 'if') {
                const value = terminalText(block);
                if (value) {
                    result.push(value);
                }
            } else {
                for (let j = 0; j < block.length; j++) {
                    const arm = block[j]!;
                    if (!arm.string && arm.value === '=>') {
                        const start = j + 1;
                        const value =
                            block[start]?.value === '{'
                                ? terminalText(block.slice(start + 1, endGroup(block, start)))
                                : firstText(block.slice(start));
                        if (value) {
                            result.push(value);
                        }
                    }
                    if (!arm.string && CLOSERS.has(arm.value)) {
                        j = endGroup(block, j);
                    }
                }
            }
        }
        i = end;
    }
    return result;
}
function siblingKeys(items: readonly IToken[], keys: ReadonlySet<string>, checkKey: (token: IToken) => void): void {
    for (let i = 0; i < items.length; i++) {
        const start = items[i]!;
        if (start.string || !['{', '['].includes(start.value)) {
            continue;
        }
        const end = endGroup(items, i);
        const siblings: IToken[] = [];
        for (let j = i + 1; j < end; j++) {
            const t = items[j]!;
            if (!t.string && CLOSERS.has(t.value)) {
                j = endGroup(items, j);
                continue;
            }
            if (t.string && (start.value === '[' || items[j - 1]?.value === '=>')) {
                siblings.push(t);
            }
        }
        if (siblings.some((t) => keys.has(t.value))) {
            for (const t of siblings) {
                if (DOTTED.test(t.value)) {
                    checkKey(t);
                }
            }
        }
    }
}

export function checkDesktopLocaleSource(file: string, source: string, keys: ReadonlySet<string>): string[] {
    if (TEST_FILE.test(file)) {
        return [];
    }
    const items = production(tokens(source));
    const errors = new Set<string>();
    const roots = new Set([...keys].map((key) => key.split('.')[0]!));
    const diagnose = (at: IToken, why: string) => {
        errors.add(`${file}:${at.line}: ${why}`);
    };
    const checkKey = (at: IToken) => {
        if (at.value !== '' && !keys.has(at.value)) {
            diagnose(at, `unknown desktop locale key ${JSON.stringify(at.value)}`);
        }
    };
    const diagnostic = DIAGNOSTIC.test(file);
    if (!TECHNICAL_KEYS.test(file) && !diagnostic) {
        siblingKeys(items, keys, checkKey);
    }
    const localScopes: Map<string, IBinding>[] = [new Map()];
    for (let i = 0; i < items.length; i++) {
        const t = items[i]!;
        if (!t.string && t.value === '{') {
            localScopes.push(new Map());
        }
        if (!t.string && t.value === '}' && localScopes.length > 1) {
            localScopes.pop();
        }
        if (!t.string && t.value === 'let') {
            const binding = localBinding(items, i);
            if (binding) {
                localScopes.at(-1)!.set(...binding);
            }
        }
        // Static key tables: includes values passed dynamically to catalogue calls.
        if (
            t.string &&
            DOTTED.test(t.value) &&
            roots.has(t.value.split('.')[0]!) &&
            !FILE_EXTENSION.test(t.value) &&
            !TECHNICAL_KEYS.test(file) &&
            !diagnostic
        ) {
            checkKey(t);
        }
        if (t.string || items[i + 1]?.value !== '(') {
            continue;
        }
        const method = items[i - 1]?.value === '.';
        const owner = items[i - 1]?.value === '::' ? items[i - 2]?.value : undefined;
        const receiver = method ? items[i - 2]?.value : undefined;
        const callArgs = args(items, i + 1);
        if (KEY_CALLS.has(t.value) || (owner === 'NoticeText' && NOTICE_VARIANTS.has(t.value))) {
            const arg =
                t.value === 'size_refusal'
                    ? callArgs[1]
                    : !method && ['text', 'count'].includes(t.value) && !callArgs[0]?.[0]?.string
                      ? callArgs[1]
                      : callArgs[0];
            const key = arg?.[0];
            // text() is overloaded by JSON/MIME readers; a catalogue key is dotted.
            if (
                key?.string &&
                (!OVERLOADED_KEYS.has(t.value) || DOTTED.test(key.value) || receiver === 'strings' || receiver === 'catalog')
            ) {
                checkKey(key);
            }
        }
        if (diagnostic) {
            continue;
        }
        if (method && t.value === 'feedback') {
            diagnose(t, 'raw feedback is not allowed; use the typed notice owner');
        }
        if (
            method &&
            t.value === 'replace' &&
            callArgs[0]?.[0]?.value === '{reason}' &&
            callArgs[1]
                ?.map((token) => token.value)
                .join('')
                .includes('error.message')
        ) {
            diagnose(t, 'raw error interpolation; use localized notice + Details');
        }
        let visible: IToken[][] = [];
        if (method && WIDGET_CALLS.has(t.value)) {
            visible = callArgs.slice(0, 1);
        } else if (owner === 'ToastItem' && t.value === 'new') {
            visible = callArgs.slice(2, 3);
        } else if (owner === 'ToastItem' && t.value === 'error') {
            visible = callArgs.slice(1, 3);
        } else if (owner === 'Dialog' && t.value === 'new') {
            visible = callArgs.slice(1, 2);
        }
        for (const arg of visible) {
            const local = bareLocal(arg);
            const binding = local
                ? localScopes
                      .slice()
                      .reverse()
                      .find((scope) => scope.has(local))
                      ?.get(local)
                : undefined;
            for (const literal of [...visibleTexts(arg), ...(binding?.literal ?? [])]) {
                if (!literalAllowed(literal.value)) {
                    diagnose(literal, `literal visible ${t.value} text; use the catalogue`);
                }
            }
            if (rawError(arg) || binding?.raw) {
                diagnose(t, 'technical error text in visible title or description; use localized notice + Details');
            }
        }
    }
    return [...errors];
}
export function collectLeafPaths(node: unknown, prefix = ''): string[] {
    if (!isRecord(node)) {
        throw new Error(`Expected object at "${prefix || '<root>'}"`);
    }

    const paths: string[] = [];

    for (const key of Object.keys(node).sort()) {
        const value = node[key];
        const dottedPath = prefix ? `${prefix}.${key}` : key;

        if (typeof value === 'string' || isPluralMessage(value)) {
            paths.push(dottedPath);
            continue;
        }

        if (isRecord(value)) {
            paths.push(...collectLeafPaths(value, dottedPath));
            continue;
        }

        throw new Error(`Unexpected value at "${dottedPath}"; expected string or object`);
    }

    return paths;
}

export function checkDesktopLocaleTree(root: string, keys: ReadonlySet<string>): string[] {
    const errors: string[] = [];
    const walk = (dir: string) => {
        for (const entry of readdirSync(path.join(root, dir), { withFileTypes: true })) {
            const file = `${dir}/${entry.name}`;
            if (entry.isDirectory()) {
                walk(file);
            } else if (entry.isFile() && file.endsWith('.rs')) {
                errors.push(...checkDesktopLocaleSource(file, readFileSync(path.join(root, file), 'utf8'), keys));
            }
        }
    };
    walk('desktop/src');
    return errors;
}
