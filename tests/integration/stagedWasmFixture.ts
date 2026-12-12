import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, WASM_ARTIFACTS } from '../../scripts/wasm-artifacts.mjs';

interface IStagedWasmFixture {
    path: string;
    module: WebAssembly.Module;
}

const projectRoot = resolve(import.meta.dirname, '../..');
const receiptPath = resolve(projectRoot, '.tmp/wasm-build-ids.json');
const sha256Pattern = /^[a-f0-9]{64}$/u;
const modules = new Map<string, IStagedWasmFixture>();

function readStageDigest(artifactId: string): string {
    const receipts = JSON.parse(readFileSync(receiptPath, 'utf8')) as Record<string, { buildId?: unknown; sha256?: unknown } | undefined>;
    const receipt = receipts?.[artifactId];
    if (
        typeof receipt?.buildId !== 'string' ||
        typeof receipt.sha256 !== 'string' ||
        !sha256Pattern.test(receipt.buildId) ||
        !sha256Pattern.test(receipt.sha256)
    ) {
        throw new Error(`Missing or invalid staged-byte receipt for ${artifactId} in ${receiptPath}`);
    }
    return receipt.sha256;
}

function readVerifiedBytes(filePath: string, expectedDigest: string): Buffer<ArrayBuffer> {
    const bytes = readFileSync(filePath);
    const actualDigest = createHash('sha256').update(bytes).digest('hex');
    if (actualDigest !== expectedDigest) {
        throw new Error(`SHA-256 mismatch (expected ${expectedDigest}, got ${actualDigest})`);
    }
    return bytes;
}

function requirePrebuiltPin(relativePath: string) {
    const artifact = PREBUILT_WASM_FILES.find((file) => getPrebuiltWasmPublicPaths(file).includes(relativePath));
    if (!artifact) {
        throw new Error(`No WASM manifest entry for ${relativePath}`);
    }
    return artifact;
}

function stagedArtifactError(filePath: string, cause: unknown) {
    const detail = cause instanceof Error ? cause.message : String(cause);
    return new Error(
        `Cannot load staged artifact ${filePath}. ${detail}. Run node scripts/ensure-wasm-artifacts.mjs from the repository root.`,
        { cause },
    );
}

export function resolvePinnedWasmGlue(relativePath: string): string {
    const filePath = resolve(projectRoot, relativePath);
    try {
        readVerifiedBytes(filePath, requirePrebuiltPin(relativePath).sha256);
        return filePath;
    } catch (cause) {
        throw stagedArtifactError(filePath, cause);
    }
}

export function loadStagedWasmFixture(relativePath: string, { testArtifactPath }: { testArtifactPath?: string } = {}): IStagedWasmFixture {
    // Negative controls can point at a missing or damaged copy. They never populate the canonical cache.
    const cached = testArtifactPath === undefined ? modules.get(relativePath) : undefined;
    if (cached) {
        return cached;
    }
    const filePath = testArtifactPath ?? resolve(projectRoot, relativePath);
    try {
        const source = WASM_ARTIFACTS.find(
            (artifact) => artifact.publicRelativePath === relativePath || artifact.desktopRelativePath === relativePath,
        );
        const digest = source ? readStageDigest(source.id) : requirePrebuiltPin(relativePath).sha256;
        const module = new WebAssembly.Module(readVerifiedBytes(filePath, digest));
        const exports = new Set(WebAssembly.Module.exports(module).map(({ name }) => name));
        const missing = source?.requiredExports.filter((name) => !exports.has(name)) ?? [];
        if (missing.length > 0) {
            throw new Error(`Missing required WASM exports: ${missing.join(', ')}`);
        }
        const fixture = { path: filePath, module };
        if (testArtifactPath === undefined) {
            modules.set(relativePath, fixture);
        }
        return fixture;
    } catch (cause) {
        throw stagedArtifactError(filePath, cause);
    }
}
