#!/usr/bin/env node
// Generate the 1x and 2x installer backgrounds in resources/ by default,
// or in desktop/assets/next/ with --next.
//
// Geometry contract with electron-builder.yml (dmg section): dmg.window opens
// standalone Finder windows at 600x450, while the artwork canvas extends to
// 1800x1200 (3600x2400 @2x) so Finder shows no blank border when opening the
// disk image wider (for example in an existing Finder tab or resized window).
// Icons stay anchored at top-left (160,185) and (440,185) with iconSize 128,
// matching the title at x=300 and the arrow on y=185. dmg-builder auto-combines
// the 1x and @2x files into a HiDPI TIFF via tiffutil, so both stay in sync.

import { createRequire } from 'node:module';
import { readdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { values } = parseArgs({ options: { next: { type: 'boolean' } } });
const output = path.join(repoRoot, values.next ? 'desktop/assets/next' : 'resources');

function resolveCanvasModule() {
    const require = createRequire(import.meta.url);
    try {
        return require('@napi-rs/canvas');
    } catch {
        const pnpmDir = path.join(repoRoot, 'node_modules', '.pnpm');
        const entry = readdirSync(pnpmDir).find((name) => name.startsWith('@napi-rs+canvas@'));
        if (!entry) {
            throw new Error('@napi-rs/canvas not found in node_modules/.pnpm');
        }
        return require(path.join(pnpmDir, entry, 'node_modules', '@napi-rs', 'canvas'));
    }
}

const { createCanvas } = resolveCanvasModule();

const WINDOW_WIDTH = 600;
const WINDOW_HEIGHT = 450;
const CANVAS_WIDTH = 1800;
const CANVAS_HEIGHT = 1200;
const ICON_CENTER_Y = 185;
const APP_ICON_X = 160;
const APPLICATIONS_X = 440;
const ICON_HALF = 64;

const COLOR_BG_TOP = '#EAEEF4';
const COLOR_BG_BOTTOM = '#D5DBE4';
const COLOR_TITLE = '#1E3A5F';
const COLOR_ARROW = '#3B82F6';

function drawBackground(scale) {
    const canvas = createCanvas(CANVAS_WIDTH * scale, CANVAS_HEIGHT * scale);
    const ctx = canvas.getContext('2d');
    ctx.scale(scale, scale);

    const gradient = ctx.createLinearGradient(0, 0, 0, WINDOW_HEIGHT);
    gradient.addColorStop(0, COLOR_BG_TOP);
    gradient.addColorStop(1, COLOR_BG_BOTTOM);
    ctx.fillStyle = gradient;
    ctx.fillRect(0, 0, CANVAS_WIDTH, WINDOW_HEIGHT);
    ctx.fillStyle = COLOR_BG_BOTTOM;
    ctx.fillRect(0, WINDOW_HEIGHT, CANVAS_WIDTH, CANVAS_HEIGHT - WINDOW_HEIGHT);

    ctx.fillStyle = COLOR_TITLE;
    ctx.font = '600 26px "Helvetica Neue", "SF Pro Display", sans-serif';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText(values.next ? 'EVB Viewer Next' : 'EVB Viewer', WINDOW_WIDTH / 2, 62);

    const shaftStart = APP_ICON_X + ICON_HALF + 26;
    const headTip = APPLICATIONS_X - ICON_HALF - 24;
    const headLength = 26;
    const headHalfWidth = 17;
    const shaftEnd = headTip - headLength + 6;

    ctx.strokeStyle = COLOR_ARROW;
    ctx.lineWidth = 11;
    ctx.lineCap = 'round';
    ctx.beginPath();
    ctx.moveTo(shaftStart, ICON_CENTER_Y);
    ctx.lineTo(shaftEnd, ICON_CENTER_Y);
    ctx.stroke();

    ctx.fillStyle = COLOR_ARROW;
    ctx.beginPath();
    ctx.moveTo(headTip, ICON_CENTER_Y);
    ctx.lineTo(headTip - headLength, ICON_CENTER_Y - headHalfWidth);
    ctx.lineTo(headTip - headLength, ICON_CENTER_Y + headHalfWidth);
    ctx.closePath();
    ctx.fill();

    return canvas.toBuffer('image/png');
}

writeFileSync(path.join(output, 'dmg-background.png'), drawBackground(1));
writeFileSync(path.join(output, 'dmg-background@2x.png'), drawBackground(2));
console.log(`Wrote ${CANVAS_WIDTH}x${CANVAS_HEIGHT} and ${CANVAS_WIDTH * 2}x${CANVAS_HEIGHT * 2} DMG backgrounds in ${output}`);
