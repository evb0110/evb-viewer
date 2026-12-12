import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { stageBrowserWasmCohorts } from './stage-browser-wasm.mjs';
import { checkoutIdentity, packWasmTransfer, restoreWasmTransfer } from './wasm-transfer.mjs';

const SHA_PATTERN = /^[a-f0-9]{40}$/u;
const SHA256_PATTERN = /^[a-f0-9]{64}$/u;
const POSITIVE_INT_PATTERN = /^[1-9]\d*$/u;

/**
 * Builds the fail-closed expected transfer specification for a restore operation.
 * When `EVB_WASM_PRODUCER_COMMIT` is supplied for a same-tree cross-run restore
 * whose synthetic merge commit differs from `HEAD`, both commits are permitted
 * while `manifest.tree === tree` and build provenance remain strictly enforced.
 * `EVB_WASM_ARCHIVE_SHA256` pins a same-run transfer to its producer job's
 * digest output instead; it is rejected for any other run.
 *
 * @param {{kind: 'browser' | 'release', commit: string, tree: string, tag: string | null, env?: NodeJS.ProcessEnv}} options
 */
export function buildExpectedRestoreTransfer({ kind, commit, tree, tag, env = process.env }) {
    const producerCommit = env.EVB_WASM_PRODUCER_COMMIT?.trim() || '';
    if (producerCommit && !SHA_PATTERN.test(producerCommit)) {
        throw new Error(`Invalid EVB_WASM_PRODUCER_COMMIT: ${producerCommit}`);
    }
    const archiveSha256 = env.EVB_WASM_ARCHIVE_SHA256?.trim().toLowerCase() || '';
    const currentRunId = env.GITHUB_RUN_ID?.trim() || '';
    const producerRunId = env.EVB_WASM_PRODUCER_RUN_ID?.trim() || '';
    const producerAttempt = env.EVB_WASM_PRODUCER_ATTEMPT?.trim();
    if (archiveSha256) {
        if (!SHA256_PATTERN.test(archiveSha256)) {
            throw new Error(`Invalid EVB_WASM_ARCHIVE_SHA256: ${archiveSha256}`);
        }
        if (
            !POSITIVE_INT_PATTERN.test(currentRunId) ||
            (producerRunId && producerRunId !== currentRunId) ||
            producerCommit ||
            !producerAttempt ||
            !POSITIVE_INT_PATTERN.test(producerAttempt)
        ) {
            throw new Error('EVB_WASM_ARCHIVE_SHA256 pins only a same-run transfer with a known producer attempt');
        }
    }
    const commits = producerCommit && producerCommit !== commit ? [commit, producerCommit] : [commit];
    return {
        kind,
        commits,
        tree,
        tag,
        runId: producerRunId || currentRunId || undefined,
        attempt: env.EVB_WASM_PRODUCER_ATTEMPT ?? env.GITHUB_RUN_ATTEMPT,
        ...(archiveSha256 ? { archiveSha256 } : {}),
    };
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectRun) {
    const [, , action, kind, archive, tag] = process.argv;
    const root = process.cwd();
    if ((kind !== 'browser' && kind !== 'release') || !archive || (kind === 'release') !== Boolean(tag)) {
        throw new Error('Usage: run-wasm-transfer.mjs <pack|restore> <browser|release> <archive> [release-tag]');
    }
    if (action === 'pack') {
        const { assertWasmArtifactsCurrent } = /** @type {{assertWasmArtifactsCurrent: (root: string) => void}} */ (
            await import(new URL('./ensure-wasm-artifacts.mjs', import.meta.url).href)
        );
        assertWasmArtifactsCurrent(root);
        await packWasmTransfer(root, archive, kind, tag);
    } else if (action === 'restore') {
        const { commit, tree } = checkoutIdentity(root);
        await restoreWasmTransfer({
            archive,
            destination: root,
            desktop: true,
            expected: buildExpectedRestoreTransfer({ kind, commit, tree, tag: tag ?? null }),
        });
        stageBrowserWasmCohorts(root);
    } else {
        throw new Error(`Unknown WASM transfer action: ${action}`);
    }
}
