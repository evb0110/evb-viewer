import {describe, expect, it} from 'vitest';
import {buildStartupPlaceholderHtml} from '@electron/window/loadStartupPlaceholder';

describe('buildStartupPlaceholderHtml', () => {
    it.each([
        {theme: 'light', background: '#ffffff', mutedText: '#52525b'},
        {theme: 'dark', background: '#18181b', mutedText: '#d4d4d8'},
    ] as const)('uses the $theme window palette regardless of the OS theme', ({theme, background, mutedText}) => {
        const html = buildStartupPlaceholderHtml('EVB Viewer', {theme});

        expect(html).toContain(`color-scheme: ${theme};`);
        expect(html).toContain(`background: ${background};`);
        expect(html).toContain(`color: ${mutedText};`);
        expect(html).not.toContain('prefers-color-scheme');
    });

    it.each([{}, {theme: 'system'}] as const)('follows the OS theme when no explicit palette applies (%j)', (options) => {
        const html = buildStartupPlaceholderHtml('EVB Viewer', options);

        expect(html).toContain('color-scheme: light dark;');
        expect(html).toContain('background: #ffffff;');
        expect(html).toMatch(/@media \(prefers-color-scheme: dark\) \{[^}]*background: #18181b;[^}]*color: #d4d4d8;/u);
    });

    it.each([
        {uiScale: 1.25, rootSize: '20px'},
        {uiScale: 0, rootSize: '13.6px'},
        {uiScale: 10, rootSize: '20px'},
        {uiScale: Number.NaN, rootSize: '16px'},
    ])('scales the text and ring with a $rootSize root at scale $uiScale', ({uiScale, rootSize}) => {
        const html = buildStartupPlaceholderHtml('EVB Viewer', {uiScale});

        expect(html).toContain(`font-size: ${rootSize};`);
        expect(html).toContain('font-size: 0.8125rem;');
        expect(html).toContain('width: 1.25rem;');
    });

    it('keeps the loading status visible with a static ring when reduced motion is preferred', () => {
        const html = buildStartupPlaceholderHtml('EVB Viewer');

        expect(html).toMatch(/@media \(prefers-reduced-motion: reduce\) \{\s*\.spinner \{ animation: none; \}/u);
        expect(html).toContain('role="status"');
        expect(html).toContain('Loading…');
    });

    it('escapes a title that contains HTML syntax', () => {
        const html = buildStartupPlaceholderHtml('EVB & "Viewer"\'s </title><b>test</b>');

        expect(html).toContain('<title>EVB &amp; &quot;Viewer&quot;&#39;s &lt;/title&gt;&lt;b&gt;test&lt;/b&gt;</title>');
    });
});
