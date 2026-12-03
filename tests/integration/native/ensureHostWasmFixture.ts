import {execFileSync} from 'node:child_process';
import {existsSync, readFileSync} from 'node:fs';
import {join} from 'node:path';

export function isHostWasmArtifact(candidatePath: string): boolean {
    if (!existsSync(candidatePath)) {
        return false;
    }
    try {
        const mod = new WebAssembly.Module(readFileSync(candidatePath));
        return WebAssembly.Module.exports(mod).some((entry) => entry.name === 'evb_pdf_image_combine_build_pdf_host');
    } catch {
        return false;
    }
}

export function ensureHostWasmBuilt(projectRoot: string): string {
    const hostTargetDir = join(projectRoot, 'native', 'target', 'wasm-host');
    const hostTargetWasm = join(hostTargetDir, 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm');
    const prebuiltCandidates = [
        process.env.EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH,
        hostTargetWasm,
        join(projectRoot, 'native', 'target-wasm-host', 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm'),
        join(projectRoot, 'resources', 'wasm', 'evb-pdf-image-combine-host.wasm'),
        join(projectRoot, 'native', 'target', 'wasm32-unknown-unknown', 'release', 'evb_pdf_image_combine.wasm'),
    ].filter((value): value is string => typeof value === 'string' && value.length > 0);

    for (const candidate of prebuiltCandidates) {
        if (isHostWasmArtifact(candidate)) {
            return candidate;
        }
    }

    execFileSync(
        'cargo',
        [
            'build',
            '--manifest-path',
            join(projectRoot, 'native', 'pdf-image-combine', 'Cargo.toml'),
            '--release',
            '--locked',
            '--target',
            'wasm32-unknown-unknown',
            '--lib',
            '--features',
            'wasm-host-io',
        ],
        {
            cwd: projectRoot,
            env: {
                ...process.env,
                CARGO_TARGET_DIR: hostTargetDir,
                RUSTFLAGS: '--cfg getrandom_backend="custom" -C target-feature=+simd128',
            },
            stdio: 'inherit',
        },
    );
    if (!isHostWasmArtifact(hostTargetWasm)) {
        throw new Error(`Built host WASM artifact missing expected exports at ${hostTargetWasm}`);
    }
    return hostTargetWasm;
}
