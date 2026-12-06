import {stageBrowserWasmCohorts} from './stage-browser-wasm.mjs';
import {checkoutIdentity, packWasmTransfer, restoreWasmTransfer} from './wasm-transfer.mjs';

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
        expected: {
            kind,
            commits: [commit],
            tree,
            tag: tag ?? null,
            runId: process.env.GITHUB_RUN_ID,
            attempt: process.env.EVB_WASM_PRODUCER_ATTEMPT ?? process.env.GITHUB_RUN_ATTEMPT,
        },
    });
    stageBrowserWasmCohorts(root);
} else {
    throw new Error(`Unknown WASM transfer action: ${action}`);
}
