import { execFileSync } from 'node:child_process';
import { mkdir } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright';
import { startBrowserIntegrationHarness } from '../run-browser-integration.mjs';
import { describePlan, planReview } from '@scripts/visual-review/plan';
import { capture } from '@scripts/visual-review/capture';
import { classifyCapture, compareCapture, readBaseline } from '@scripts/visual-review/compare';
import { writeReview } from '@scripts/visual-review/report';

async function main() {
    const { values, cases } = planReview(process.argv.slice(2));
    if (values.help || values.list) {
        console.log(describePlan());
        if (values.list) {
            console.log(`\nSelection: ${cases.length} captures\n${cases.map((item) => item.id).join('\n')}`);
        }
        return;
    }
    const baseline = values.compare === undefined ? null : await readBaseline(resolve(values.compare));
    const checkout = {
        revision: execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim(),
        dirty: Boolean(execFileSync('git', ['status', '--porcelain'], { encoding: 'utf8' }).trim()),
    };
    const out = resolve(values.out ?? `.devkit/visual-review/${new Date().toISOString().replaceAll(':', '-')}`);
    await mkdir(resolve(out, '..'), { recursive: true });
    await mkdir(out);
    for (const path of ['images', 'accessibility', 'failures', 'sheets', 'before']) {
        await mkdir(join(out, path));
    }
    console.log(`Capturing ${cases.length} states in ${out}`);
    if (values.prebuilt) {
        process.env.EVB_BROWSER_INTEGRATION_USE_PREBUILT = '1';
    }
    const prebuilt = process.env.EVB_BROWSER_INTEGRATION_USE_PREBUILT?.trim() === '1';
    if (!prebuilt) {
        execFileSync(process.execPath, ['scripts/ensure-wasm-artifacts.mjs'], { stdio: 'inherit' });
    }
    const controller = new AbortController();
    const { signal } = controller;
    for (const name of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
        process.once(name, () => controller.abort());
    }
    const server = await startBrowserIntegrationHarness({ launchChromiumServer: false, onPhase: console.log, abortSignal: signal });
    const captures = [];
    let runtime;
    try {
        const browser = await chromium.launch({ headless: true });
        try {
            runtime = {
                chromium: browser.version(),
                server: prebuilt ? 'prebuilt' : 'dev',
                host: `${process.platform}-${process.arch}`,
                dpr: 1,
            };
            for (const item of cases) {
                signal.throwIfAborted();
                const result = await capture(browser, server.origin, out, item);
                const comparison = baseline ? await compareCapture(baseline, runtime, out, result) : null;
                const rerun = `pnpm run visual:review${prebuilt ? ' --prebuilt' : ''} --states=${item.state.id} --profiles=${item.profile.id} --locales=${item.locale}`;
                const row = { ...result, comparison, rerun };
                captures.push(row);
                const count = result.notes.length;
                console.log(
                    `[${captures.length}/${cases.length}] ${item.id} ${classifyCapture(row).cliLabel}${count ? ` · ${count} ${count === 1 ? 'note' : 'notes'}` : ''}`,
                );
            }
        } finally {
            await browser.close();
        }
    } finally {
        await server.stop();
    }
    signal.throwIfAborted();
    const result = await writeReview(out, {
        runtime,
        checkout,
        captures,
        baseline: baseline ? { checkout: baseline.checkout, runtime: baseline.runtime } : null,
    });
    console.log(result.summary);
    console.log(join(out, 'index.html'));
    if (result.failed || result.unmatched) {
        process.exitCode = 1;
    }
}
main().catch((error) => {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 1;
});
