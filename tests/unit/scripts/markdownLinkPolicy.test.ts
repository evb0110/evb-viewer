import {spawnSync} from 'node:child_process';
import {existsSync, globSync, readFileSync, realpathSync} from 'node:fs';
import {dirname, extname, isAbsolute, relative, resolve, sep} from 'node:path';
import {fileURLToPath} from 'node:url';
import {decodeHTML} from 'entities';
import {marked, type MarkedToken, type Token} from 'marked';
import {describe, expect, it} from 'vitest';

interface IMarkdownLink {
    line: number;
    target: string;
}

const EXTERNAL_LINK = /^(?:https?:\/\/|mailto:|file:|evb:|t3-thread:)/iu;
// github-slugger's discarded Unicode categories, with its exceptions for
// alphabetic code points, ASCII spaces and hyphens.
const SLUG_DISCARDED = /(?![ \-\p{Alphabetic}])[\p{No}\p{Pe}\p{Pf}\p{Pi}\p{Ps}\p{Po}\p{Pd}\p{S}\p{Cc}\p{Co}\p{Cf}\p{Cn}\p{Z}]/gu;

function headingText(tokens: Token[]): string {
    return (tokens as MarkedToken[])
        .map((token) => {
            switch (token.type) {
                case 'codespan':
                case 'escape':
                    return token.text;
                case 'text':
                    return token.tokens ? headingText(token.tokens) : decodeHTML(token.text);
                case 'link':
                case 'strong':
                case 'em':
                case 'del':
                    return headingText(token.tokens);
                default:
                    return '';
            }
        })
        .join('');
}

function parseMarkdown(markdown: string) {
    const source = markdown.replace(/\r\n?/gu, '\n');
    const anchors = new Set<string>();
    const links: IMarkdownLink[] = [];

    // Marked supplies raw tokens without offsets. Nested blocks can have their
    // indentation or quote markers removed, so follow their source lines in order.
    function tokenRange(raw: string, from: number, limit: number) {
        if (from + raw.length <= limit && source.startsWith(raw, from)) {
            return [from, from + raw.length] as const;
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
        return [start, Math.min(end, limit)] as const;
    }

    function visit(tokens: Token[], from: number, limit: number) {
        for (const token of tokens as MarkedToken[]) {
            const [start, end] = tokenRange(token.raw, from, limit);
            from = end;
            if (token.type === 'heading') {
                const base = headingText(token.tokens).toLowerCase().replace(SLUG_DISCARDED, '').replaceAll(' ', '-');
                let slug = base;
                for (let suffix = 1; anchors.has(slug); suffix += 1) {
                    slug = `${base}-${suffix}`;
                }
                anchors.add(slug);
            }
            if (token.type === 'link') {
                links.push({line: source.slice(0, start).split('\n').length, target: token.href});
            } else if (token.type === 'list') {
                visit(token.items, start, end);
            } else if (token.type === 'table') {
                visit(
                    [token.header, ...token.rows].flatMap((row) => row.flatMap((cell) => cell.tokens)),
                    start,
                    end,
                );
            } else if ('tokens' in token && token.tokens) {
                visit(token.tokens, start, end);
            }
        }
    }

    visit(marked.lexer(source), 0, source.length);
    return {anchors, links};
}

function markdownFiles(root: string) {
    const git = spawnSync('git', ['ls-files', '-z', '--', '*.md'], {cwd: root, encoding: 'utf8'});
    if (git.status === 0) {
        return [...new Set(git.stdout.split('\0').filter(Boolean))];
    }
    return globSync(['**/*.md', '.github/**/*.md'], {
        cwd: root,
        exclude: ['.git', '.devkit', '.nuxt', '.output', '**/node_modules', '**/target', '**/dist'],
    }).sort();
}

function isOutside(root: string, path: string) {
    const subpath = relative(root, path);
    return subpath === '..' || subpath.startsWith(`..${sep}`) || isAbsolute(subpath);
}

function linkProblem(root: string, sourcePath: string, target: string, anchorsFor: (path: string) => Set<string>) {
    const href = decodeHTML(target);
    if (EXTERNAL_LINK.test(href)) {
        return;
    }
    const hash = href.indexOf('#');
    const location = hash === -1 ? href : href.slice(0, hash);
    let path: string;
    let anchor: string;
    try {
        path = decodeURIComponent(location.split('?', 1)[0] ?? '');
        anchor = hash === -1 ? '' : decodeURIComponent(href.slice(hash + 1));
    } catch {
        return 'invalid URL encoding';
    }
    const candidate = path.startsWith('/') ? resolve(root, `.${path}`) : resolve(dirname(sourcePath), path || sourcePath);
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

describe('Markdown link parsing', () => {
    it('finds inline links with titles and reports their source lines while ignoring examples', () => {
        const markdown = [
            '```md',
            '[same](same.md)',
            '```',
            '~~~',
            '[skip](skip.md)',
            '~~~',
            '`` `[skip](skip.md)` ``',
            '',
            '> [same](same.md)',
            '> [wrapped](<a file.md> "title")',
            '',
            '- [multi',
            '  line](a(b).md) and [next](next.md)',
            '',
            '\\[escaped](skip.md)',
            '',
            '| Head |',
            '| --- |',
            '| [cell](table.md) |',
            '',
            'See [guide][g], [collapsed][], and [shortcut].',
            '',
            '[g]: ref-target.md',
            '[collapsed]: collapsed.md',
            '[shortcut]: shortcut.md',
        ].join('\n');

        expect(parseMarkdown(markdown).links).toEqual([
            {line: 9, target: 'same.md'},
            {line: 10, target: 'a file.md'},
            {line: 12, target: 'a(b).md'},
            {line: 13, target: 'next.md'},
            {line: 19, target: 'table.md'},
            {line: 21, target: 'ref-target.md'},
            {line: 21, target: 'collapsed.md'},
            {line: 21, target: 'shortcut.md'},
        ]);
    });

    it('slugifies visible heading text and reserves already used suffixes', () => {
        const markdown = [
            '# Élan _**API**_ &amp; `read_file`!',
            '# Duplicate',
            '# Duplicate-1',
            '# Duplicate',
            '# Duplicate',
            '',
            'Setext **heading**',
            '------------------',
            '```',
            '# Not a heading',
            '```',
        ].join('\n');

        expect([...parseMarkdown(markdown).anchors]).toEqual([
            'élan-api--read_file',
            'duplicate',
            'duplicate-1',
            'duplicate-2',
            'duplicate-3',
            'setext-heading',
        ]);
    });

    it('checks encoded fragments and rejects dangling anchors and paths outside the checkout', () => {
        const root = realpathSync(fileURLToPath(new URL('../../../', import.meta.url)));
        const source = resolve(root, 'README.md');
        const {anchors} = parseMarkdown('# Élan\n');
        expect(linkProblem(root, source, '#%C3%A9lan', () => anchors)).toBeUndefined();
        expect(linkProblem(root, source, '#missing', () => anchors)).toBe('heading #missing does not exist');
        expect(linkProblem(root, source, 'README.md/missing.md', () => anchors)).toBe('target does not exist');
        expect(linkProblem(root, source, '../README.md', () => anchors)).toBe('target escapes repository');
        expect(linkProblem(root, source, 'evb://README.md#missing', () => anchors)).toBeUndefined();
    });
});

it('keeps repository Markdown links and heading anchors valid', () => {
    const root = realpathSync(fileURLToPath(new URL('../../../', import.meta.url)));
    const files = markdownFiles(root);
    expect(files.length).toBeGreaterThan(0);
    const parsed = new Map<string, ReturnType<typeof parseMarkdown>>();
    function documentAt(path: string) {
        const cached = parsed.get(path);
        if (cached) {
            return cached;
        }
        const document = parseMarkdown(readFileSync(path, 'utf8'));
        parsed.set(path, document);
        return document;
    }

    const failures: string[] = [];
    for (const file of files) {
        const source = resolve(root, file);
        for (const {line, target} of documentAt(source).links) {
            const problem = linkProblem(root, source, target, (path) => documentAt(path).anchors);
            if (problem) {
                failures.push(`${file}:${line} ${target} (${problem})`);
            }
        }
    }

    expect(failures, failures.join('\n')).toEqual([]);
});
