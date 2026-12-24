import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';

type Token = { value: string; line: number; string?: boolean };
const TEST_FILE = /(?:^|\/)(?:tests(?:\/|\.rs$)|[^/]+_tests\.rs$)/u;
const DIAGNOSTIC = /(?:^|\/)(?:probe|profile_inspect|view_check)\.rs$/u;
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
const NOTICE_VARIANTS = new Set(['Key', 'Limit', 'Count', 'FileName']);
const WORDS_ALLOWED =
    /^(?:EVB Viewer(?: Next)?|EVB|PDFs?|DJVU|DjVu|OCR|MCP|GPUI|JPEG|JPG|PNG|WebP|TIFF?|GIF|BMP|DOCX|SVG|RGB|RGBA|sRGB|CMYK|CPU|GPU|RAM|DPI|MiB|GiB|KB|MB|GB|B|mm|cm|in|pt|px|ms|s|Ctrl|Shift|Alt|Cmd|Enter|Escape|Tab|Space|Backspace|Delete|Home|End|PageUp|PageDown|F(?:[1-9]|1[0-2]))$/u;

function tokens(source: string): Token[] {
    const out: Token[] = [];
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
                } else end++;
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
            if (raw[1] === 'r') out.push({ value: source.slice(start, end), line: at, string: true });
            consume(found < 0 ? end : end + close.length);
            continue;
        }
        if (rest[0] === '"' || rest.startsWith('b"')) {
            const byte = rest[0] === 'b';
            const start = i + (byte ? 2 : 1);
            let end = start;
            while (end < source.length && source[end] !== '"') end += source[end] === '\\' ? 2 : 1;
            if (!byte) out.push({ value: source.slice(start, end), line: at, string: true });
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
function endGroup(items: readonly Token[], start: number): number {
    const stack: string[] = [];
    for (let i = start; i < items.length; i++) {
        const t = items[i]!;
        if (t.string) continue;
        const close = CLOSERS.get(t.value);
        if (close) {
            stack.push(close);
            continue;
        }
        if (stack.at(-1) === t.value) {
            stack.pop();
            if (stack.length === 0) return i;
        }
    }
    return items.length - 1;
}
function production(items: Token[]): Token[] {
    const out: Token[] = [];
    for (let i = 0; i < items.length; i++) {
        if (!items[i]!.string && items[i]!.value === '#' && items[i + 1]?.value === '[') {
            const end = endGroup(items, i + 1);
            const attr = items
                .slice(i + 2, end)
                .map((t) => t.value)
                .join('');
            if (attr === 'cfg(test)' || attr === 'test' || attr === 'gpui::test') {
                i = end + 1;
                while (items[i]?.value === '#' && items[i + 1]?.value === '[') i = endGroup(items, i + 1) + 1;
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
                    if (value === ';' || (!item && value === ',')) break;
                    if (value === '}') {
                        i--;
                        break;
                    }
                    if (value === '{') {
                        i = endGroup(items, i);
                        break;
                    }
                    if (value === '(' || value === '[') i = endGroup(items, i);
                    i++;
                }
                continue;
            }
            i = end;
            continue;
        }
        out.push(items[i]!);
    }
    return out;
}
function args(items: readonly Token[], open: number): Token[][] {
    const result: Token[][] = [[]];
    for (let i = open + 1; i < items.length; i++) {
        const t = items[i]!;
        if (!t.string && t.value === ')') break;
        if (!t.string && t.value === ',') {
            result.push([]);
            continue;
        }
        if (!t.string && CLOSERS.has(t.value)) {
            const end = endGroup(items, i);
            result.at(-1)!.push(...items.slice(i, end + 1));
            i = end;
        } else result.at(-1)!.push(t);
    }
    return result;
}
function firstText(arg: readonly Token[]): Token | undefined {
    if (arg[0]?.string) return arg[0];
    if (arg[0]?.value === 'Some' && arg[1]?.value === '(') return firstText(arg.slice(2));
    if (arg[0]?.value === 'format' && arg[1]?.value === '!' && arg[2]?.value === '(' && arg[3]?.string) return arg[3];
    return undefined;
}
function literalAllowed(value: string): boolean {
    if (value === 'v{version}') return true; // version number, not prose
    const literal = value
        .trim()
        .replace(/\{[^{}]*\}|\\u\{[0-9A-Fa-f]+\}|\\[nrt]/gu, '')
        .trim();
    const clean = literal.replace(/^[\p{P}\p{S}\s]+|[\p{P}\p{S}\s]+$/gu, '');
    return !/[\p{L}]/u.test(literal) || WORDS_ALLOWED.test(clean) || (FILE_EXTENSION.test(literal) && !literal.includes(' '));
}
export function checkDesktopLocaleSource(
    file: string,
    source: string,
    keys: ReadonlySet<string>,
    legacy: ReadonlySet<string> = new Set(),
): string[] {
    if (TEST_FILE.test(file)) return [];
    const items = production(tokens(source));
    const errors = new Set<string>();
    const roots = new Set([...keys].map((key) => key.split('.')[0]!));
    const diagnose = (at: Token, why: string) => {
        errors.add(`${file}:${at.line}: ${why}`);
    };
    const checkKey = (at: Token) => {
        if (at.value !== '' && !keys.has(at.value)) diagnose(at, `unknown desktop locale key ${JSON.stringify(at.value)}`);
    };
    const allowLegacy = legacy.has(file);
    const diagnostic = DIAGNOSTIC.test(file);
    for (let i = 0; i < items.length; i++) {
        const t = items[i]!;
        // Static key tables: includes values passed dynamically to catalogue calls.
        if (
            t.string &&
            DOTTED.test(t.value) &&
            roots.has(t.value.split('.')[0]!) &&
            !FILE_EXTENSION.test(t.value) &&
            !TECHNICAL_KEYS.test(file) &&
            !diagnostic
        )
            checkKey(t);
        if (t.string || items[i + 1]?.value !== '(') continue;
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
            )
                checkKey(key);
        }
        if (diagnostic) continue;
        if (!allowLegacy && method && t.value === 'feedback') diagnose(t, 'raw feedback is not allowed; use the typed notice owner');
        if (
            !allowLegacy &&
            method &&
            t.value === 'replace' &&
            callArgs[0]?.[0]?.value === '{reason}' &&
            callArgs[1]
                ?.map((token) => token.value)
                .join('')
                .includes('error.message')
        )
            diagnose(t, 'raw error interpolation; use localized notice + Details');
        let visible: Token[][] = [];
        if (method && WIDGET_CALLS.has(t.value)) visible = callArgs.slice(0, 1);
        else if (owner === 'ToastItem' && t.value === 'new') visible = callArgs.slice(2, 3);
        else if (owner === 'ToastItem' && t.value === 'error') visible = callArgs.slice(1, 3);
        else if (owner === 'Dialog' && t.value === 'new') visible = callArgs.slice(1, 2);
        for (const arg of visible) {
            const literal = firstText(arg);
            if (literal && !literalAllowed(literal.value)) diagnose(literal, `literal visible ${t.value} text; use the catalogue`);
            const expr = arg.map((token) => (token.string ? '""' : token.value)).join('');
            if (!allowLegacy && (/\b(?:error|err|reason)\.(?:message|to_string)\b/u.test(expr) || /^(?:Some\()?raw_message\b/u.test(expr)))
                diagnose(t, 'technical error text in visible title or description; use localized notice + Details');
        }
    }
    return [...errors];
}
export function checkDesktopLocaleTree(root: string, keys: ReadonlySet<string>, legacy: ReadonlySet<string>): string[] {
    const errors: string[] = [];
    const walk = (dir: string) => {
        for (const entry of readdirSync(path.join(root, dir), { withFileTypes: true })) {
            const file = `${dir}/${entry.name}`;
            if (entry.isDirectory()) walk(file);
            else if (entry.isFile() && file.endsWith('.rs'))
                errors.push(...checkDesktopLocaleSource(file, readFileSync(path.join(root, file), 'utf8'), keys, legacy));
        }
    };
    walk('desktop/src');
    return errors;
}
