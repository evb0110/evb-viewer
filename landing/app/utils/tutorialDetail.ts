import type { TTutorialFilm } from '~/utils/tutorialCatalog';
import { detailScale, gestureAt, tutorialFps } from '~~/shared/tutorialGesture';

type TDetail = TTutorialFilm['details'][number];

function highlight(ctx: CanvasRenderingContext2D, radius: number, opacity: number) {
    ctx.globalAlpha = opacity;
    ctx.beginPath();
    ctx.arc(0, 0, radius, 0, 2 * Math.PI);
    ctx.lineWidth = 4.6;
    ctx.strokeStyle = '#fff';
    ctx.stroke();
    ctx.lineWidth = 2.3;
    ctx.strokeStyle = '#a33d00';
    ctx.stroke();
    ctx.globalAlpha = 1;
}

function pointer(ctx: CanvasRenderingContext2D) {
    ctx.beginPath();
    ctx.moveTo(0, 0);
    ctx.lineTo(0.75, 17);
    ctx.lineTo(5.1, 12.5);
    ctx.lineTo(8.9, 20);
    ctx.lineTo(12.1, 18.4);
    ctx.lineTo(8.4, 11);
    ctx.lineTo(14.9, 11);
    ctx.closePath();
    ctx.lineJoin = 'round';
    ctx.strokeStyle = '#fff';
    ctx.lineWidth = 3;
    ctx.stroke();
    ctx.fillStyle = '#142437';
    ctx.fill();
}

export function drawDetail(
    canvas: HTMLCanvasElement,
    sheet: HTMLImageElement,
    film: TTutorialFilm,
    crop: TDetail,
    frame: number,
    phone: boolean,
) {
    const { x, y, w, h, top, gesture } = crop;
    const ctx = canvas.getContext('2d');
    if (!ctx || sheet.naturalWidth < w || sheet.naturalHeight < top + h) {
        return false;
    }
    if (canvas.width !== w) {
        canvas.width = w;
    }
    if (canvas.height !== h) {
        canvas.height = h;
    }
    ctx.drawImage(sheet, 0, top, w, h, 0, 0, w, h);
    if (gesture) {
        const start = Math.round(crop.start * tutorialFps);
        const count = Math.round(crop.end * tutorialFps) - start;
        const tip = gestureAt(gesture, frame - start, count, phone);
        ctx.save();
        ctx.translate(tip.x * detailScale - x, tip.y * detailScale - y);
        ctx.scale(detailScale, detailScale);
        if (tip.radius) {
            highlight(ctx, tip.radius, tip.opacity);
        }
        if (!phone) {
            ctx.scale(tip.x > film.width - 18 ? -1 : 1, tip.y > film.height - 24 ? -1 : 1);
            pointer(ctx);
        }
        ctx.restore();
    }
    return true;
}
