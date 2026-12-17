import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { buildIconBundle, prefixSvgIds } from '../../../packages/icons/iconBundle';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));

function extractIds(markup: string): string[] {
    return [...markup.matchAll(/\sid=(["'])([^\s"']+)\1/gu)].map((match) => match[2] ?? '');
}

describe('packages/icons build-time SVG ID prefixing', () => {
    it('prefixes id definitions, url(#...), href="#...", and SMIL references deterministically without touching colors or classes', () => {
        const input = [
            '<defs>',
            '<mask id="a"><circle cx="1" cy="1" r="1" fill="#fff"/></mask>',
            '<linearGradient id="a0"><stop stop-color="#a"/></linearGradient>',
            '</defs>',
            '<g class="a" mask="url(#a)" fill="url(#a0)">',
            '<use href="#a" xlink:href="#a0"/>',
            '<animate begin="a.end;a0.begin"/>',
            '</g>',
        ].join('');

        const first = prefixSvgIds(input, 'circle-flags:gb');
        const second = prefixSvgIds(input, 'circle-flags:gb');

        expect(first).toBe(second);
        expect(first).toContain('id="evb-icon_circle-flags_gb_0"');
        expect(first).toContain('id="evb-icon_circle-flags_gb_1"');
        expect(first).toContain('mask="url(#evb-icon_circle-flags_gb_0)"');
        expect(first).toContain('fill="url(#evb-icon_circle-flags_gb_1)"');
        expect(first).toContain('href="#evb-icon_circle-flags_gb_0"');
        expect(first).toContain('xlink:href="#evb-icon_circle-flags_gb_1"');
        expect(first).toContain('begin="evb-icon_circle-flags_gb_0.end;evb-icon_circle-flags_gb_1.begin"');
        // Unrelated attributes and hex colors remain untouched.
        expect(first).toContain('class="a"');
        expect(first).toContain('stop-color="#a"');
    });

    it('gives every bundled flag icon unique, build-stable SVG IDs', () => {
        const flags = [
            'circle-flags:gb',
            'circle-flags:ru',
            'circle-flags:fr',
            'circle-flags:de',
            'circle-flags:es',
            'circle-flags:it',
            'circle-flags:pt',
            'circle-flags:br',
            'circle-flags:nl',
        ] as const;

        const firstBuild = buildIconBundle(repoRoot, { icons: flags });
        const secondBuild = buildIconBundle(repoRoot, { icons: flags });

        expect(firstBuild).toEqual(secondBuild);

        const allIds = new Set<string>();
        for (const flag of flags) {
            const icon = firstBuild[flag];
            expect(icon).toBeDefined();
            const ids = extractIds(icon!.body);
            expect(ids.length).toBeGreaterThan(0);
            for (const id of ids) {
                expect(allIds.has(id), `colliding SVG id ${id} in ${flag}`).toBe(false);
                allIds.add(id);
                expect(icon!.body).toContain(`url(#${id})`);
            }
        }
    });

    it('prefixes internal IDs in custom SVG collections too', () => {
        const tempDir = mkdtempSync(path.join(tmpdir(), 'evb-icon-custom-'));
        try {
            writeFileSync(
                path.join(tempDir, 'alpha.svg'),
                '<svg viewBox="0 0 16 16"><defs><clipPath id="clip"><rect width="16" height="16"/></clipPath></defs><g clip-path="url(#clip)"/></svg>',
            );
            writeFileSync(
                path.join(tempDir, 'beta.svg'),
                '<svg viewBox="0 0 16 16"><defs><clipPath id="clip"><rect width="16" height="16"/></clipPath></defs><g clip-path="url(#clip)"/></svg>',
            );

            const bundle = buildIconBundle(repoRoot, {
                icons: [],
                customCollections: [{ prefix: 'custom', dir: tempDir }],
            });

            const alphaIds = extractIds(bundle['custom:alpha']!.body);
            const betaIds = extractIds(bundle['custom:beta']!.body);
            expect(alphaIds).toEqual(['evb-icon_custom_alpha_0']);
            expect(betaIds).toEqual(['evb-icon_custom_beta_0']);
            expect(bundle['custom:alpha']!.body).toContain('clip-path="url(#evb-icon_custom_alpha_0)"');
            expect(bundle['custom:beta']!.body).toContain('clip-path="url(#evb-icon_custom_beta_0)"');
        } finally {
            rmSync(tempDir, { recursive: true, force: true });
        }
    });

    it('keeps @iconify/utils out of the client AppIcon runtime module', () => {
        const source = readFileSync(path.join(repoRoot, 'packages/icons/AppIcon.ts'), 'utf8');
        expect(source).not.toContain('@iconify/utils');
        expect(source).not.toContain('replaceIDs');
    });
});
