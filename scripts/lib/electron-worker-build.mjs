/** @satisfies {import('esbuild').BuildOptions} */
export const electronNodeBundleOptions = {
    bundle: true,
    minify: true,
    keepNames: true,
    platform: 'node',
    tsconfig: 'tsconfig.base.json',
};
