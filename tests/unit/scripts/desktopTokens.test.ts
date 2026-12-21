import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { CSS_PATH, TOKENS_PATH, hex, parseColor, renderTokens, resolveTokens } from '../../../desktop/scripts/tokens.mjs';

const css = readFileSync(CSS_PATH, 'utf8');

function token(name: string) {
    const found = resolveTokens(css).find((entry) => entry.name === name);
    if (!found) {
        throw new Error(`No token ${name}`);
    }
    return found;
}

describe('desktop design tokens', () => {
    it('match Stable main.css; run node desktop/scripts/tokens.mjs after a CSS change', () => {
        expect(readFileSync(TOKENS_PATH, 'utf8')).toBe(renderTokens(css));
    });

    it('fail on drift in either mode', () => {
        const changed = css.replace('--app-document-viewer-bg: #191a19;', '--app-document-viewer-bg: #191a1a;');
        expect(changed).not.toBe(css);
        expect(renderTokens(changed)).not.toBe(renderTokens(css));
    });

    it('resolve oklch and color-mix as the browser does', () => {
        expect(hex(parseColor('oklch(57.7% 0.245 27.325)') ?? [0, 0, 0, 0])).toBe('0xe7000bff');
        const active = token('--app-toolbar-control-active-bg');
        expect([hex(active.light.value as never), hex(active.dark.value as never)]).toEqual(['0xe7e8e9ff', '0x363b3cff']);
        const scrim = token('--app-modal-scrim');
        expect([hex(scrim.light.value as never), hex(scrim.dark.value as never)]).toEqual(['0x1f201e3d', '0x0000007a']);
        const thumb = token('--app-scrollbar-thumb');
        expect([hex(thumb.light.value as never), hex(thumb.dark.value as never)]).toEqual(['0xa4a19bff', '0x93918bff']);
    });

    it('carry lengths in pixels at the 16 px root and shadows per mode', () => {
        expect(token('--app-toolbar-row-height').light).toEqual({ kind: 'length', value: 47 });
        expect(token('--app-shadow-popup').dark).toMatchObject({ kind: 'shadow', value: [{ x: 0, y: 6, blur: 24, spread: 0 }] });
        expect(token('--app-duration-menu').light).toEqual({ kind: 'duration', value: 100 });
    });
});
