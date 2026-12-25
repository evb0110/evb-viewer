/** Run the feed in a dedicated process. The Landing handlers use process globals for Nitro auto-imports. */
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { openDrillTls, policySchema, releaseFromDirectory, startPrivateUpdateFeed, syntheticDesktopRelease } from './privateUpdateFeed';
import { runPrivateFeedSmoke, smokeTags } from './privateUpdateFeedSmoke';

const catalogSchema = v.strictObject({
    releases: v.array(v.strictObject({ tag: v.string(), dir: v.string(), publishedAt: v.string(), deferred: v.optional(v.boolean()) })),
    policy: v.optional(policySchema, {}),
});
const port = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(65535));

async function main() {
    const { values } = parseArgs({
        options: {
            work: { type: 'string' },
            catalog: { type: 'string' },
            smoke: { type: 'boolean' },
            'http-port': { type: 'string' },
            'https-port': { type: 'string' },
            seconds: { type: 'string' },
            tls: { type: 'string' },
        },
    });
    const tlsDir = values.tls ? resolve(values.tls) : undefined;
    if (tlsDir && !values.work && !values.catalog && !values.smoke) {
        const { caDerPath } = await openDrillTls(tlsDir);
        process.stdout.write((await readFile(caDerPath)).toString('base64') + '\n');
        return;
    }
    if (!values.work || Boolean(values.catalog) === Boolean(values.smoke)) {
        throw new Error('Expected --work <new directory> with --smoke or --catalog <json>, or only --tls <directory>');
    }
    const seconds = v.parse(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(14400)), Number(values.seconds ?? 1800));
    const workDir = resolve(values.work);
    const spec = values.catalog ? v.parse(catalogSchema, JSON.parse(await readFile(values.catalog, 'utf8'))) : null;
    const releases = spec ? [] : Object.values(smokeTags).map((tag) => syntheticDesktopRelease(tag));
    const deferred = new Map<string, () => ReturnType<typeof releaseFromDirectory>>();
    if (spec && values.catalog) {
        const root = dirname(resolve(values.catalog));
        for (const { tag, dir, publishedAt, deferred: later } of spec.releases) {
            if (deferred.has(tag) || releases.some((r) => r.tag === tag)) {
                throw new Error('Duplicate catalog tag ' + tag);
            }
            const load = () => releaseFromDirectory(tag, resolve(root, dir), publishedAt);
            if (later) {
                deferred.set(tag, load);
            } else {
                releases.push(await load());
            }
        }
    }
    await mkdir(workDir, { mode: 0o700 });
    const feed = await startPrivateUpdateFeed({
        workDir,
        releases,
        deferred,
        policy: spec?.policy ?? { activeNightlyTag: smokeTags.nightly },
        httpPort: v.parse(port, Number(values['http-port'] ?? 0)),
        httpsPort: v.parse(port, Number(values['https-port'] ?? 0)),
        ...(tlsDir ? { tlsDir } : {}),
    });
    const control = join(workDir, 'control.token');
    try {
        const endpoints = {
            httpOrigin: feed.httpOrigin,
            httpsOrigin: feed.httpsOrigin,
            caDer: feed.tls.caDerPath,
            caPem: feed.tls.caPemPath,
            predecessor: feed.predecessorEndpoints,
        };
        await writeFile(join(workDir, 'endpoints.json'), JSON.stringify(endpoints, null, 2));
        if (values.smoke) {
            const result = await runPrivateFeedSmoke(feed);
            await writeFile(join(workDir, 'report.json'), JSON.stringify(result, null, 2));
            process.stdout.write(
                JSON.stringify({ ok: result.ok, checks: result.checks.length, failures: result.checks.filter((check) => !check.ok) }) +
                    '\n',
            );
            process.exitCode = result.ok ? 0 : 1;
        } else {
            await writeFile(control, feed.controlToken, { mode: 0o600, flag: 'wx' });
            process.stdout.write(JSON.stringify(endpoints) + '\n');
            await new Promise<void>((done) => {
                const timeout = setTimeout(stop, seconds * 1000);
                function stop() {
                    clearTimeout(timeout);
                    process.off('SIGTERM', stop);
                    process.off('SIGINT', stop);
                    done();
                }
                process.once('SIGTERM', stop);
                process.once('SIGINT', stop);
            });
        }
    } finally {
        await feed.close();
        await rm(control, { force: true });
        await writeFile(join(workDir, 'requests.json'), JSON.stringify(feed.requests, null, 2));
    }
}
await main();
