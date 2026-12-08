import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {stageBrowserWasmCohorts} from './stage-browser-wasm.mjs';
import {checkoutIdentity, packWasmTransfer, restoreWasmTransfer} from './wasm-transfer.mjs';

const SHA_PATTERN = /^[a-f0-9]{40}$/u;

/**
 * Builds the fail-closed expected transfer specification for a restore operation.
 * When `EVB_WASM_PRODUCER_COMMIT` is supplied for a same-tree cross-run restore
 * whose synthetic merge commit differs from `HEAD`, both commits are permitted
 * while `manifest.tree === tree` and build provenance remain strictly enforced.
 *
 * @param {{kind: 'browser' | 'release', commit: string, tree: string, tag: string | null, env?: NodeJS.ProcessEnv}} options
 */
export function buildExpectedRestoreTransfer({kind, commit, tree, tag, env = process.env}) {
    const producerCommit = env.EVB_WASM_PRODUCER_COMMIT?.trim() || '';
    if (producerCommit && !SHA_PATTERN.test(producerCommit)) {
        throw new Error(`Invalid EVB_WASM_PRODUCER_COMMIT: ${producerCommit}`);
    }
    const commits = producerCommit && producerCommit !== commit ? [commit, producerCommit] : [commit];
    return {
        kind,
        commits,
        tree,
        tag,
        runId: env.EVB_WASM_PRODUCER_RUN_ID || env.GITHUB_RUN_ID,
        attempt: env.EVB_WASM_PRODUCER_ATTEMPT ?? env.GITHUB_RUN_ATTEMPT,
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
        const {assertWasmArtifactsCurrent} = /** @type {{assertWasmArtifactsCurrent: (root: string) => void}} */ (
            await import(new URL('./ensure-wasm-artifacts.mjs', import.meta.url).href)
        );
        assertWasmArtifactsCurrent(root);
        await packWasmTransfer(root, archive, kind, tag);
    } else if (action === 'restore') {
        const {commit, tree} = checkoutIdentity(root);
        await restoreWasmTransfer({
            archive,
            destination: root,
            desktop: true,
            expected: buildExpectedRestoreTransfer({kind, commit, tree, tag: tag ?? null}),
        });
        stageBrowserWasmCohorts(root);
    } else {
        throw new Error(`Unknown WASM transfer action: ${action}`);
    }
}
