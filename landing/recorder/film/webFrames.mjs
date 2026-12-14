import { createCanvas, loadImage } from '@napi-rs/canvas';
import path from 'node:path';

const ease = (t) => t * t * (3 - 2 * t);
const interpolate = (from, to, t) => from.map((v, i) => v + (to[i] - v) * ease(t));
const arrow = [
    [0, 20],
    [5.5, 15],
    [9.5, 24],
    [13, 22.5],
    [9, 13.8],
    [16.5, 13.5],
];
const full = [0, 0, 1280];
const comparison = [0, 88, 960];
const search = [0, 92, 960];

// On the first shot, match the measured edges of the scanned page to the last
// frame of the folio camera. The viewer may reserve space for a scrollbar.
function camera(shot, start, i) {
    if (shot === 'scan') {
        const scale = start.width / 1240;
        return interpolate([start.x - 20 * scale, start.y - 114 * scale, 1280 * scale], full, Math.max(0, Math.min(1, (i - 12) / 23)));
    }
    if (['choose-original', 'original', 'choose-cleaned', 'cleaned'].includes(shot)) {
        return comparison;
    }
    if (['first', 'choose-second', 'second'].includes(shot)) {
        return search;
    }
    return full;
}

// Like the desktop film, reframe the capture and draw a pointer at the actual
// click locations. No UI, OCR text, or search highlights are synthesized.
export async function* webFrames(folder, take, { width, height }) {
    const canvas = createCanvas(width, height);
    const ctx = canvas.getContext('2d');
    ctx.imageSmoothingQuality = 'high';
    let previous;
    let lastView = full;
    let cursor;
    for (const { file, frames, cursor: target, click, fade = 0 } of take.steps) {
        const current = await loadImage(path.join(folder, file));
        const name = path.basename(file, '.png');
        let view;
        let pixels;
        let previousPose;
        for (let i = 0; i < frames; i++) {
            const blend = fade ? Math.min(1, (i + 1) / fade) : 1;
            const move = Math.min(1, (i + 1) / Math.min(16, frames));
            const active = target && click && i >= frames - 5;
            const end = camera(name, take.start, i);
            const zoom = name === 'scan' ? 1 : Math.min(1, (i + 1) / Math.min(20, frames));
            view = interpolate(lastView, end, zoom);
            const [x, y, w] = view;
            // Entirely still frames can reuse the preceding raster.
            const pointer = target ? interpolate(cursor ?? target, target, move) : [];
            const pose = [...view, blend, ...pointer, active ? i : -1];
            if (!previousPose || pose.some((value, j) => value !== previousPose[j])) {
                previousPose = pose;
                const scale = width / w;
                ctx.save();
                ctx.scale(scale, scale);
                ctx.translate(-x, -y);
                if (previous && blend < 1) {
                    ctx.drawImage(previous, 0, 0, 1280, 800);
                    ctx.globalAlpha = blend;
                }
                ctx.drawImage(current, 0, 0, 1280, 800);
                ctx.globalAlpha = 1;
                if (target) {
                    const [cx, cy] = pointer;
                    ctx.translate(cx, cy);
                    if (active) {
                        ctx.strokeStyle = 'rgba(18,136,213,0.85)';
                        ctx.lineWidth = 2;
                        ctx.beginPath();
                        ctx.arc(0, 0, 9 + 2 * (i - frames + 5), 0, 2 * Math.PI);
                        ctx.stroke();
                        ctx.scale(0.88, 0.88);
                    }
                    ctx.strokeStyle = '#fff';
                    ctx.lineWidth = 2;
                    ctx.fillStyle = '#111';
                    ctx.beginPath();
                    ctx.moveTo(0, 0);
                    for (const [ax, ay] of arrow) {
                        ctx.lineTo(ax, ay);
                    }
                    ctx.closePath();
                    ctx.stroke();
                    ctx.fill();
                }
                ctx.restore();
                pixels = Buffer.from(canvas.data());
            }
            yield pixels;
        }
        cursor = target;
        lastView = view;
        previous = current;
    }
}
