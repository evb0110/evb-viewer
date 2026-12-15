import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { partition } from 'es-toolkit/array';
import { escape } from 'es-toolkit/string';
import type { TBaseline, TReviewRow, TRuntime } from './compare';
import { writeSheets } from './sheets';

interface IRun {
    readonly checkout: TBaseline['checkout'];
    readonly runtime: TRuntime;
    readonly baseline: Pick<TBaseline, 'checkout' | 'runtime'> | null;
    readonly captures: readonly TReviewRow[];
}

function describe(row: TReviewRow) {
    const diff = row.comparison;
    if (row.error) {
        return 'Capture failed';
    }
    if (diff?.status === 'changed') {
        return `${diff.pixels.toLocaleString('en')} pixels changed · largest channel difference ${diff.maxDelta}/255`;
    }
    if (diff && 'reason' in diff) {
        return `Comparison ${diff.status} · ${diff.reason}`;
    }
    return diff ? 'Identical pixels' : 'Captured';
}

function galleryCard(row: TReviewRow) {
    const { id, profile, comparison } = row;
    const image = (file: string, label: string) =>
        `<a href="${file}"><img src="${file}" loading="lazy" alt="${label} · ${id}">${label}</a>`;
    const before = comparison?.status === 'changed' ? image(comparison.image, 'Before') : '';
    const current = row.image ? image(row.image, before ? 'After' : 'Full resolution') : '';
    const diagnostic = row.diagnostic ? `<a href="${row.diagnostic}">Failure screenshot</a>` : '';
    const aria = row.aria ? `<a href="${row.aria}">Accessibility tree</a>` : '';
    const notes = [row.error, ...row.notes]
        .filter(Boolean)
        .map((note) => `<pre>${escape(note ?? '')}</pre>`)
        .join('');
    return `<article id="${id}" class="${before ? 'pair' : ''}">
        <h3><a href="#${id}">${id}</a></h3>
        <small>${profile.width} × ${profile.height} · ${escape(describe(row))}</small>
        <div class="images">${before}${current}</div>
        <p>${escape(row.review)}</p>
        ${notes}${diagnostic}${aria}
        <details><summary>Reproduce</summary><code>${row.rerun}</code></details>
    </article>`;
}

function gallery(run: IRun, sheets: Awaited<ReturnType<typeof writeSheets>>, summary: string) {
    const { runtime, checkout, captures } = run;
    const flagged = captures.filter((row) => row.error || row.notes.length || (row.comparison && row.comparison.status !== 'identical'));
    const [subtle, priority] = partition(
        flagged,
        (row) => !row.notes.length && row.comparison?.status === 'changed' && row.comparison.maxDelta === 1,
    );
    const links = (rows: TReviewRow[]) => rows.map((row) => `<a href="#${row.id}">${row.id}</a>`).join(' ');
    return `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>EVB Viewer · Visual review</title>
<style>
*{box-sizing:border-box}body{margin:0 auto;padding:clamp(16px,3vw,48px);max-width:1700px;color:#172a42;background:#f1f4f8;font:16px/1.5 system-ui}
h1,h2,h3{line-height:1.2;margin:0 0 .45em}h2{margin-top:1.6em}h1{font-size:clamp(28px,4vw,46px);letter-spacing:-.04em}
a{color:#055c89;text-underline-offset:3px}a:hover{color:#9a3705}small{color:#495f76}summary{cursor:pointer;margin-top:10px}
nav{display:flex;flex-wrap:wrap;gap:10px 18px}main,.images{display:grid;gap:18px;grid-template-columns:repeat(auto-fit,minmax(min(100%,460px),1fr))}
article{background:white;border:1px solid #d2dce7;padding:18px;border-radius:12px;overflow-wrap:anywhere}article:target{outline:3px solid #117aae}
.pair{grid-column:1/-1}.images{margin-top:12px;font-size:14px}.images a{text-align:center}img{display:block;max-width:100%;max-height:75vh;margin:0 auto 8px;border:1px solid #d2dce7}
pre{white-space:pre-wrap;background:#fff2dc;color:#773809;padding:10px}code{font-size:14px}p{max-width:78ch}
</style><body>
<header><h1>EVB Viewer · Visual review</h1>
<b>${summary}</b>
<p>Chromium ${runtime.chromium} · ${runtime.host} · ${runtime.server} · checkout ${checkout.revision.slice(0, 12)}${checkout.dirty ? ' (modified)' : ''}
 · <a href="manifest.json">Manifest</a></p>
<p>Check the sheets first, then open individual images at full size. Capture status and automated hints leave the visual judgment to you.</p></header>
${priority.length ? `<h2>Inspect first</h2><nav>${links(priority)}</nav>` : ''}
${subtle.length ? `<details><summary>Only 1/255 channel differences (${subtle.length})</summary><nav>${links(subtle)}</nav></details>` : ''}
<h2>Contact sheets</h2><nav>${sheets.map((sheet) => `<a href="${sheet.file}">${sheet.file.slice(7)}</a>`).join('')}</nav>
<h2>Captures</h2><main>${captures.map(galleryCard).join('\n')}</main></body></html>`;
}

export async function writeReview(out: string, run: IRun) {
    const { captures } = run;
    const sheets = await writeSheets(out, captures);
    const failed = captures.filter((c) => !c.image).length;
    const flagged = captures.filter((c) => c.notes.length).length;
    const changed = captures.filter((c) => c.comparison?.status === 'changed').length;
    const identical = captures.filter((c) => c.comparison?.status === 'identical').length;
    const count = captures.length;
    const unmatched = run.baseline ? count - changed - identical : 0;
    const summary =
        `${count - failed}/${count} captured · ${flagged} with notes` +
        (run.baseline ? ` · ${changed} changed · ${identical} identical · ${unmatched} uncomparable` : '');
    const manifest = { schemaVersion: 1, ...run, summary: { count, failed, flagged, changed, identical, unmatched }, sheets };
    await writeFile(join(out, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
    await writeFile(join(out, 'index.html'), gallery(run, sheets, summary));
    return { summary, failed, unmatched };
}
