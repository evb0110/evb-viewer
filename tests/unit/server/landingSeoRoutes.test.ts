import { existsSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { LANDING_PAGE_PATHS } from '@landing/shared/localeRoutes';
import { buildLandingLlmsTxt, buildLandingRobotsTxt } from '@landing/shared/seo';

const REPO_ROOT = path.resolve(import.meta.dirname, '../../..');

describe('landing SEO and discovery routes', () => {
    it('allows all crawlers on public landing pages while disallowing /api/', () => {
        const robotsTxt = buildLandingRobotsTxt('https://evb-viewer.com/');

        expect(robotsTxt).toBe(
            ['User-agent: *', 'Allow: /', 'Disallow: /api/', '', 'Sitemap: https://evb-viewer.com/sitemap.xml', ''].join('\n'),
        );
        expect(robotsTxt).not.toContain('GPTBot');
        expect(robotsTxt).not.toContain('ChatGPT-User');
        expect(robotsTxt).not.toContain('PerplexityBot');
        expect(robotsTxt).not.toContain('Claude-Web');
    });

    it('renders llms.txt with valid site pages, repository docs, and local MCP details', () => {
        const llmsTxt = buildLandingLlmsTxt({
            siteUrl: 'https://preview.evb-viewer.com/',
            webAppUrl: 'https://web.evb-viewer.com/',
            githubOwner: 'evb0110',
            githubRepo: 'evb-viewer',
        });

        expect(llmsTxt.startsWith('# EVB Viewer\n\n> ')).toBe(true);
        expect(llmsTxt).toContain('https://web.evb-viewer.com');
        expect(llmsTxt).toContain('macOS 14+');
        expect(llmsTxt).toContain('Windows 10 1803+');
        expect(llmsTxt).toContain('Linux glibc 2.35+ .deb');
        expect(llmsTxt).toContain('signed and notarized on macOS');
        expect(llmsTxt).toContain('http://127.0.0.1:38671');
        expect(llmsTxt).toContain('agent-mcp/bearer-token');
        expect(llmsTxt).toContain('--mcp-proxy');
        expect(llmsTxt).not.toContain('scripts/evb-mcp-proxy.mjs');

        const landingPaths = new Set<string>(LANDING_PAGE_PATHS);
        const siteLinks = [...llmsTxt.matchAll(/https:\/\/preview\.evb-viewer\.com(\/[^\s)]*)/gu)].map((match) => match[1] ?? '/');
        expect(siteLinks.length).toBeGreaterThanOrEqual(6);
        for (const sitePath of siteLinks) {
            if (sitePath === '/sitemap.xml') {
                continue;
            }
            expect(landingPaths.has(sitePath)).toBe(true);
        }

        const repoDocPaths = [...llmsTxt.matchAll(/https:\/\/github\.com\/evb0110\/evb-viewer\/blob\/main\/([^\s)]+)/gu)].map(
            (match) => match[1] ?? '',
        );
        expect(repoDocPaths.length).toBeGreaterThanOrEqual(5);
        for (const repoDocPath of repoDocPaths) {
            expect(existsSync(path.join(REPO_ROOT, repoDocPath))).toBe(true);
        }
    });
});
