import { describe, expect, it } from 'vitest';
import { buildStartupPlaceholderHtml } from '@electron/window/loadStartupPlaceholder';

describe('buildStartupPlaceholderHtml', () => {
    it('escapes a title that contains HTML syntax', () => {
        const html = buildStartupPlaceholderHtml('EVB & "Viewer"\'s </title><b>test</b>');

        expect(html).toContain('<title>EVB &amp; &quot;Viewer&quot;&#39;s &lt;/title&gt;&lt;b&gt;test&lt;/b&gt;</title>');
    });
});
