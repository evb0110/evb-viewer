import { createProductEnvWithoutPopplerOracle } from '@scripts/externalPdfOracle.mjs';

const RETIRED_NATIVE_TOOL_ENV_VARS = [
    'EVB_PDFTOPPM_PATH',
    'EVB_PDFTOTEXT_PATH',
    'EVB_PDFINFO_PATH',
    'EVB_PDFIMAGES_PATH',
    'EVB_SCAN_CLEANUP_PATH',
    'EVB_NATIVE_TOOL_ALLOW_PACKAGED_DIAGNOSTIC_PATHS',
    'PDFTOTEXT_PATH',
] as const;

const EXTRA_RETIRED_NATIVE_TOOL_BINARIES = ['evb-scan-cleanup', 'evb-pdf-image-combine'] as const;

const RETIRED_NATIVE_TOOL_PATTERN =
    /(?:^|[\s"'/\\=:(])(?:(?:pdftoppm|pdftotext|pdfinfo|pdfimages|pdftocairo|evb-scan-cleanup|evb-pdf-image-combine)(?:\.exe)?|evb-(?:qpdf|tesseract(?:-[^\s"'/\\):,;]+)?|djvulibre)\.(?:mjs|wasm)|evb-(?:scan-cleanup(?:-threads)?|pdf-image-combine-host|pdf-page-ops|raster-io)\.wasm)(?=$|[\s"'/\\):,;])/iu;

export function stripRetiredNativeToolEnv(
    env: NodeJS.ProcessEnv,
    options: { shadowDirRoot?: string; platform?: NodeJS.Platform } = {},
): NodeJS.ProcessEnv {
    const cleaned = createProductEnvWithoutPopplerOracle(env, {
        ...(options.shadowDirRoot === undefined ? {} : { shadowDirRoot: options.shadowDirRoot }),
        ...(options.platform === undefined ? {} : { platform: options.platform }),
        extraBlockedTools: EXTRA_RETIRED_NATIVE_TOOL_BINARIES,
    });
    for (const key of RETIRED_NATIVE_TOOL_ENV_VARS) {
        Reflect.deleteProperty(cleaned, key);
    }
    return cleaned;
}

export function assertNoRetiredNativeToolRequests(sources: readonly string[]) {
    const violations: string[] = [];
    for (const source of sources) {
        for (const rawLine of source.split(/\r?\n/u)) {
            const line = rawLine.trim();
            if (line.length === 0) {
                continue;
            }
            if (RETIRED_NATIVE_TOOL_PATTERN.test(line)) {
                violations.push(line);
            }
        }
    }
    if (violations.length > 0) {
        throw new Error(
            `Packaged app requested or referenced a retired native tool (${violations.length} occurrence(s)):\n` +
                violations.slice(0, 20).join('\n'),
        );
    }
}

export function assertNoPackagedRendererFailures(failures: string[]) {
    if (failures.length > 0) {
        throw new Error(`Packaged app reported ${failures.length} error(s):\n${failures.join('\n')}`);
    }
}
