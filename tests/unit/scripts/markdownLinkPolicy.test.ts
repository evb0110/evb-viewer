import { fileURLToPath } from 'node:url';
import { checkRepositoryMarkdownLinks, parseMarkdown } from '@scripts/ci/check-markdown-links.mjs';
import { describe, expect, it } from 'vitest';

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
            { line: 9, target: 'same.md' },
            { line: 10, target: 'a file.md' },
            { line: 12, target: 'a(b).md' },
            { line: 13, target: 'next.md' },
            { line: 19, target: 'table.md' },
            { line: 21, target: 'ref-target.md' },
            { line: 21, target: 'collapsed.md' },
            { line: 21, target: 'shortcut.md' },
        ]);
    });
});

it('keeps repository Markdown links and heading anchors valid', () => {
    const root = fileURLToPath(new URL('../../../', import.meta.url));
    const { fileCount, failures } = checkRepositoryMarkdownLinks(root);
    expect(fileCount).toBeGreaterThan(0);
    expect(failures, failures.join('\n')).toEqual([]);
});
