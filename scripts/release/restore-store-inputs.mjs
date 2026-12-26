import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { stageBrowserWasmCohorts } from '../stage-browser-wasm.mjs';
import { checkoutIdentity, RELEASE_SHARED_ARCHIVE, restoreWasmTransfer, TRANSFER_REPOSITORY } from '../wasm-transfer.mjs';

/**
 * @typedef {{name: string, expired?: boolean, state: string, digest: string | null, size: number}} IStoreAsset
 * @param {{tagName: string, isDraft: boolean, publishedAt: string | null, assets: IStoreAsset[]}} release
 * @param {string} tag
 */
export function assertStoreReleaseAsset(release, tag) {
    if (!/^v\d+\.\d+\.\d+$/u.test(tag) || release.tagName !== tag || release.isDraft !== false || !release.publishedAt) {
        throw new Error(`Store inputs require the published release for ${tag}`);
    }
    const asset = release.assets.find(({ name }) => name === RELEASE_SHARED_ARCHIVE);
    if (
        !asset ||
        asset.expired ||
        asset.state !== 'uploaded' ||
        !/^sha256:[a-f0-9]{64}$/u.test(asset.digest ?? '') ||
        !Number.isSafeInteger(asset.size) ||
        asset.size <= 0
    ) {
        throw new Error(`Missing, expired or unpinned Store asset ${RELEASE_SHARED_ARCHIVE} for ${tag}`);
    }
    return asset;
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
    const tag = process.argv[2];
    if (!tag) {
        throw new Error('Usage: restore-store-inputs.mjs <release-tag>');
    }
    /** @param {string[]} args */
    const gh = (...args) => execFileSync('gh', args, { encoding: 'utf8' }).trim();
    const release = JSON.parse(gh('release', 'view', tag, '--repo', TRANSFER_REPOSITORY, '--json', 'tagName,isDraft,publishedAt,assets'));
    const asset = assertStoreReleaseAsset(release, tag);
    const root = process.cwd();
    const { commit, tree } = checkoutIdentity(root);
    const tagCommit = checkoutIdentity(root, `refs/tags/${tag}`).commit;
    if (commit !== tagCommit) {
        throw new Error(`Store checkout ${commit} differs from ${tag} (${tagCommit})`);
    }
    const scratch = mkdtempSync(path.join(tmpdir(), 'evb-store-inputs-'));
    try {
        const archive = path.join(scratch, RELEASE_SHARED_ARCHIVE);
        gh('release', 'download', tag, '--repo', TRANSFER_REPOSITORY, '--pattern', RELEASE_SHARED_ARCHIVE, '--output', archive);
        const bytes = readFileSync(archive);
        const digest = `sha256:${createHash('sha256').update(bytes).digest('hex')}`;
        if (digest !== asset.digest || bytes.length !== asset.size) {
            throw new Error(`Store release asset digest or size differs for ${tag}`);
        }
        await restoreWasmTransfer({
            archive,
            destination: root,
            expected: {
                kind: 'release',
                commits: [tagCommit],
                tree,
                tag,
                sourceRefs: [`refs/tags/${tag}`, 'refs/heads/main', 'refs/heads/electron'],
            },
        });
        stageBrowserWasmCohorts(root);
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}
