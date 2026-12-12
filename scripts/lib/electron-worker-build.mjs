import { join } from 'node:path';

/** @satisfies {import('esbuild').BuildOptions} */
export const electronNodeBundleOptions = {
    bundle: true,
    minify: true,
    keepNames: true,
    platform: 'node',
    tsconfig: 'tsconfig.base.json',
};

/** @param {import('../../packages/electron-worker-bundles/electronWorkerBundles.js').IWorkerBundleEntry} bundle
 *  @param {string} outDir
 */
export function workerBundleBuildOptions(bundle, outDir) {
    return {
        ...electronNodeBundleOptions,
        entryPoints: [bundle.entryPoint],
        format: bundle.format,
        outfile: join(outDir, bundle.fileName),
    };
}
