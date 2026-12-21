#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { existsSync, globSync, readFileSync, realpathSync } from 'node:fs';
import { dirname, extname, isAbsolute, relative, resolve, sep } from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { decodeHTML } from 'entities';
import { marked } from 'marked';

const EXTERNAL_LINK = /^(?:https?:\/\/|mailto:|file:|evb:|t3-thread:)/iu;
// github-slugger's discarded Unicode categories, with its exceptions for
// alphabetic code points, ASCII spaces and hyphens.
const SLUG_DISCARDED = /(?![ \-\p{Alphabetic}])[\p{No}\p{Pe}\p{Pf}\p{Pi}\p{Ps}\p{Po}\p{Pd}\p{S}\p{Cc}\p{Co}\p{Cf}\p{Cn}\p{Z}]/gu;

/**
 * @typedef {{ line: number; target: string }} IMarkdownLink
 */

/**
 * @param {readonly unknown[]} tokens
 * @returns {string}
 */
function headingText(tokens) {
    return tokens
        .map((rawToken) => {
            if (!rawToken || typeof rawToken !== 'object' || !('type' in rawToken)) {
                return '';
            }
            const token = /** @type {{ type: string; text?: string; tokens?: readonly unknown[] }} */ (rawToken);
            switch (token.type) {
                case 'codespan':
                case 'escape':
                    return token.text ?? '';
                case 'text':
                    return token.tokens ? headingText(token.tokens) : decodeHTML(token.text ?? '');
                case 'link':
                case 'strong':
                case 'em':
                case 'del':
                    return token.tokens ? headingText(token.tokens) : '';
                default:
                    return '';
            }
        })
        .join('');
}

/**
 * @param {string} markdown
 * @returns {{ anchors: Set<string>; links: IMarkdownLink[] }}
 */
export function parseMarkdown(markdown) {
    const source = markdown.replace(/\r\n?/gu, '\n');
    /** @type {Set<string>} */
    const anchors = new Set();
    /** @type {IMarkdownLink[]} */
    const links = [];

    // Marked supplies raw tokens without offsets. Nested blocks can have their
    // indentation or quote markers removed, so follow their source lines in order.
    /**
     * @param {string} raw
     * @param {number} from
     * @param {number} limit
     * @returns {readonly [number, number]}
     */
    function tokenRange(raw, from, limit) {
        if (from + raw.length <= limit && source.startsWith(raw, from)) {
            return [from, from + raw.length];
        }
        const [first = '', ...rest] = raw.split('\n');
        const match = source.indexOf(first, from);
        const start = match >= 0 && match + first.length <= limit ? match : from;
        let end = start + first.length;
        for (const line of rest) {
            const newline = source.indexOf('\n', end);
            if (newline === -1 || newline >= limit) {
                break;
            }
            const lineStart = newline + 1;
            const lineEnd = source.indexOf('\n', lineStart);
            const index = source.indexOf(line, lineStart);
            end = index !== -1 && (lineEnd === -1 || index <= lineEnd) ? index + line.length : lineStart;
        }
        return [start, Math.min(end, limit)];
    }

    /**
     * @param {readonly unknown[]} tokens
     * @param {number} from
     * @param {number} limit
     */
    function visit(tokens, from, limit) {
        for (const rawToken of tokens) {
            if (!rawToken || typeof rawToken !== 'object' || !('type' in rawToken) || !('raw' in rawToken)) {
                continue;
            }
            const token =
                /**
                 * @type {{
                 *   type: string;
                 *   raw: string;
                 *   href?: string;
                 *   tokens?: readonly unknown[];
                 *   items?: readonly unknown[];
                 *   header?: readonly { tokens: readonly unknown[] }[];
                 *   rows?: readonly (readonly { tokens: readonly unknown[] }[])[];
                 * }}
                 */ (rawToken);
            const [start, end] = tokenRange(token.raw, from, limit);
            from = end;
            if (token.type === 'heading' && token.tokens) {
                const base = headingText(token.tokens).toLowerCase().replace(SLUG_DISCARDED, '').replaceAll(' ', '-');
                let slug = base;
                for (let suffix = 1; anchors.has(slug); suffix += 1) {
                    slug = `${base}-${suffix}`;
                }
                anchors.add(slug);
            }
            if (token.type === 'link' && typeof token.href === 'string') {
                links.push({ line: source.slice(0, start).split('\n').length, target: token.href });
            } else if (token.type === 'list' && token.items) {
                visit(token.items, start, end);
            } else if (token.type === 'table' && token.header && token.rows) {
                visit(
                    [token.header, ...token.rows].flatMap((row) => row.flatMap((cell) => cell.tokens)),
                    start,
                    end,
                );
            } else if (token.tokens) {
                visit(token.tokens, start, end);
            }
        }
    }

    visit(marked.lexer(source), 0, source.length);
    return { anchors, links };
}

/**
 * @param {string} root
 * @returns {string[]}
 */
export function markdownFiles(root) {
    const git = spawnSync('git', ['ls-files', '-z', '--', '*.md'], { cwd: root, encoding: 'utf8' });
    if (git.status === 0) {
        return [...new Set(git.stdout.split('\0').filter(Boolean))];
    }
    return globSync(['**/*.md', '.github/**/*.md'], {
        cwd: root,
        exclude: ['.git', '.devkit', '.nuxt', '.output', '**/node_modules', '**/target', '**/dist'],
    }).sort();
}

/**
 * @param {string} root
 * @param {string} targetPath
 * @returns {boolean}
 */
function isOutside(root, targetPath) {
    const subpath = relative(root, targetPath);
    return subpath === '..' || subpath.startsWith(`..${sep}`) || isAbsolute(subpath);
}

/**
 * @param {string} root
 * @param {string} sourcePath
 * @param {string} target
 * @param {(path: string) => Set<string>} anchorsFor
 * @returns {string | undefined}
 */
export function linkProblem(root, sourcePath, target, anchorsFor) {
    const href = decodeHTML(target);
    if (EXTERNAL_LINK.test(href)) {
        return undefined;
    }
    const hash = href.indexOf('#');
    const location = hash === -1 ? href : href.slice(0, hash);
    let targetPath;
    let anchor;
    try {
        targetPath = decodeURIComponent(location.split('?', 1)[0] ?? '');
        anchor = hash === -1 ? '' : decodeURIComponent(href.slice(hash + 1));
    } catch {
        return 'invalid URL encoding';
    }
    const candidate = targetPath.startsWith('/') ? resolve(root, `.${targetPath}`) : resolve(dirname(sourcePath), targetPath || sourcePath);
    if (isOutside(root, candidate)) {
        return 'target escapes repository';
    }
    if (!existsSync(candidate)) {
        return 'target does not exist';
    }
    const actualPath = realpathSync(candidate);
    if (isOutside(root, actualPath)) {
        return 'target escapes repository';
    }
    if (anchor && extname(actualPath).toLowerCase() === '.md' && !anchorsFor(actualPath).has(anchor)) {
        return `heading #${anchor} does not exist`;
    }
    return undefined;
}

/**
 * @param {string} rawRoot
 * @returns {{ fileCount: number; failures: string[] }}
 */
export function checkRepositoryMarkdownLinks(rawRoot) {
    const root = realpathSync(rawRoot);
    const files = markdownFiles(root);
    /** @type {Map<string, { anchors: Set<string>; links: IMarkdownLink[] }>} */
    const parsed = new Map();
    /** @param {string} docPath */
    function documentAt(docPath) {
        const cached = parsed.get(docPath);
        if (cached) {
            return cached;
        }
        const document = parseMarkdown(readFileSync(docPath, 'utf8'));
        parsed.set(docPath, document);
        return document;
    }

    /** @type {string[]} */
    const failures = [];
    for (const file of files) {
        const source = resolve(root, file);
        for (const { line, target } of documentAt(source).links) {
            const problem = linkProblem(root, source, target, (docPath) => documentAt(docPath).anchors);
            if (problem) {
                failures.push(`${file}:${line} ${target} (${problem})`);
            }
        }
    }
    return { fileCount: files.length, failures };
}

function main() {
    let root = fileURLToPath(new URL('../../', import.meta.url));
    for (let index = 2; index < process.argv.length; index += 1) {
        const arg = process.argv[index];
        if (arg === '--root') {
            const next = process.argv[index + 1];
            if (!next) {
                process.stderr.write('Missing value for --root\n');
                process.exit(2);
            }
            root = resolve(next);
            index += 1;
        } else if (arg?.startsWith('--root=')) {
            root = resolve(arg.slice('--root='.length));
        } else {
            process.stderr.write(`Unknown argument: ${arg}\n`);
            process.exit(2);
        }
    }

    const { fileCount, failures } = checkRepositoryMarkdownLinks(root);
    if (fileCount === 0) {
        process.stderr.write(`No Markdown files found under ${root}\n`);
        process.exit(1);
    }
    if (failures.length > 0) {
        process.stderr.write(`${failures.join('\n')}\n`);
        process.exit(1);
    }
    process.stdout.write(`Markdown links and anchors valid across ${fileCount} file(s).\n`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    main();
}
