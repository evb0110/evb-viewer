import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {copyFileSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {isDeepStrictEqual} from 'node:util';
import {EVB_ML_SIMD_ORACLE_PATH, SCAN_PRIMITIVES_SIMD_ORACLE_PATH} from './build-scan-primitives-simd-oracle.mjs';
import {browserWasmCohorts} from './stage-browser-wasm.mjs';
import {
    BROWSER_WASM_PUBLIC_PATHS,
    getPrebuiltWasmPublicPaths,
    PREBUILT_WASM_FILES,
    REQUIRED_WEB_WASM_ASSETS,
    WASM_ARTIFACTS,
} from './wasm-artifacts.mjs';

/**
 * @typedef {import('./wasm-transfer.d.mts').TTransferKind} TTransferKind
 * @typedef {import('./wasm-transfer.d.mts').IExpectedTransfer} IExpectedTransfer
 * @typedef {import('./wasm-transfer.d.mts').IRestoreTransferOptions} IRestoreTransferOptions
 * @typedef {import('./wasm-transfer.d.mts').ITransferAttestation} ITransferAttestation
 * @typedef {import('./wasm-transfer.d.mts').ITransferProducer} ITransferProducer
 * @typedef {import('./wasm-transfer.d.mts').ITransferFile} ITransferFile
 * @typedef {import('./wasm-transfer.d.mts').IWasmStageRecord} IWasmStageRecord
 * @typedef {{source: {bytes: number, sha256: string}, models: ITransferFile[]}} ITransferOcr
 * @typedef {{
 *   schemaVersion: number, kind: TTransferKind, commit: string, tree: string, tag: string | null, version: string | null,
 *   producer: ITransferProducer, toolchain: {rustc: string, cargo: string}, recipe: typeof WASM_ARTIFACTS,
 *   abi: typeof REQUIRED_WEB_WASM_ASSETS, buildIds: Record<string, IWasmStageRecord>, sourceArchive: ITransferOcr['source'] | null,
 *   files: ITransferFile[]
 * }} ITransferManifest
 */

export const TRANSFER_REPOSITORY = 'evb0110/evb-viewer';
export const BROWSER_WASM_ARCHIVE = 'browser-wasm.tar';
export const RELEASE_SHARED_ARCHIVE = 'release-shared-build.tar';
const MANIFEST = 'transfer-manifest.json';
const RECEIPT = '.tmp/wasm-build-ids.json';
export const VERIFIED_WASM_RECEIPT = '.tmp/verified-wasm-transfer.json';
const WASM_PATHS = [...BROWSER_WASM_PUBLIC_PATHS, RECEIPT];
const BROWSER_ONLY_WASM_PATHS = [SCAN_PRIMITIVES_SIMD_ORACLE_PATH, EVB_ML_SIMD_ORACLE_PATH];

/** @param {TTransferKind} kind */
function transferWasmPaths(kind) {
    return kind === 'browser' ? [...WASM_PATHS, ...BROWSER_ONLY_WASM_PATHS] : WASM_PATHS;
}
const DESKTOP_RENDERER = 'nuxt-output/public/';
const RELEASE_ROOTS = ['dist-electron', 'nuxt-output/public'];
const RELEASE_ENTRYPOINTS = [
    'dist-electron/main.js',
    'dist-electron/preload.cjs',
    'dist-electron/package.json',
    'nuxt-output/public/electron/index.html',
];
const WORKFLOWS = {browser: 'ci.yml', release: 'release.yml'};
const SHA = /^[a-f0-9]{40}$/u;
const SHA256 = /^[a-f0-9]{64}$/u;
const POSITIVE_INTEGER = /^[1-9][0-9]*$/u;

/** @param {string} cwd @param {string} executable @param {string[]} args @param {{input?: string | Buffer}} [options] */
function command(cwd, executable, args, options) {
    return execFileSync(executable, args, {cwd, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024, ...options}).trimEnd();
}

/** @param {string} root @param {string} relative */
function readJson(root, relative) {
    return JSON.parse(readFileSync(path.join(root, relative), 'utf8'));
}

/** @param {string} relative */
function memberPath(relative) {
    return relative.split('/').every((part) => /^[\w.@()+-]+$/u.test(part) && part !== '.' && part !== '..');
}

/** @param {string} root @param {string} relative */
function fileEntry(root, relative) {
    const file = path.join(root, relative);
    if (!lstatSync(file).isFile()) {
        throw new Error(`Transfer member is not a regular file: ${relative}`);
    }
    const bytes = readFileSync(file);
    return {path: relative, bytes: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex')};
}

/** @param {string} relative @param {string | null} activePdf */
function isReleaseOutput(relative, activePdf) {
    const rendererPath = relative.startsWith(DESKTOP_RENDERER) ? relative.slice(DESKTOP_RENDERER.length) : '';
    if (rendererPath.startsWith('pdf/') && rendererPath !== 'pdf/assets.json' && !rendererPath.startsWith(`pdf/${activePdf}/`)) {
        return false;
    }
    if (/^wasm\/evb-(?:tesseract-.*\.(?:mjs|wasm)|pdf-image-combine-host\.wasm)$/u.test(rendererPath)) {
        return false;
    }
    return (
        RELEASE_ROOTS.some((root) => relative.startsWith(`${root}/`)) &&
        !relative.split('/').some((part) => part.startsWith('.') && part !== '.pdfjs-version') &&
        !/\.(?:map|meta\.json)$/u.test(relative)
    );
}

/** @param {string} root @param {string} directory @param {string | null} activePdf @returns {string[]} */
function releaseOutputPaths(root, directory, activePdf) {
    return readdirSync(path.join(root, directory), {withFileTypes: true}).flatMap((entry) => {
        const relative = `${directory}/${entry.name}`;
        if (!entry.isDirectory() && !isReleaseOutput(relative, activePdf)) {
            return [];
        }
        return entry.isDirectory() ? releaseOutputPaths(root, relative, activePdf) : [relative];
    });
}

let contractsAliasHookRegistered = false;

function ensureContractsAliasHook() {
    if (contractsAliasHookRegistered) {
        return;
    }
    contractsAliasHookRegistered = true;
    const contractsDir = fileURLToPath(new URL('../packages/contracts/', import.meta.url));
    registerHooks({
        resolve(specifier, context, nextResolve) {
            if (specifier.startsWith('@contracts/')) {
                const subpath = specifier.slice('@contracts/'.length);
                const target = path.join(contractsDir, /\.(?:[cm]?js|ts)$/u.test(subpath) ? subpath : `${subpath}.ts`);
                return nextResolve(pathToFileURL(target).href, context);
            }
            return nextResolve(specifier, context);
        },
    });
}

/** @returns {Promise<ITransferOcr>} */
async function bundledOcr() {
    /** @type {typeof import('../packages/contracts/ocrLanguages.js')} */
    let ocrLanguagesModule;
    /** @type {typeof import('./runtimeBinaryManifest.js')} */
    let runtimeManifestModule;
    try {
        [ocrLanguagesModule, runtimeManifestModule] = await Promise.all([
            import('../packages/contracts/ocrLanguages.js'),
            import('./runtimeBinaryManifest.js'),
        ]);
    } catch (error) {
        if (/** @type {{code?: string}} */ (error)?.code !== 'ERR_MODULE_NOT_FOUND') {
            throw error;
        }
        // Plain Node 26 runs release finalization without pnpm or tsx; strip
        // types natively and map `@contracts/*` to packages/contracts/*.ts.
        ensureContractsAliasHook();
        const ocrLanguagesUrl = new URL('../packages/contracts/ocrLanguages.ts', import.meta.url).href;
        const runtimeManifestUrl = new URL('./runtimeBinaryManifest.ts', import.meta.url).href;
        [ocrLanguagesModule, runtimeManifestModule] = await Promise.all([import(ocrLanguagesUrl), import(runtimeManifestUrl)]);
    }
    const {BUNDLED_OCR_LANGUAGE_CODES, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256} = ocrLanguagesModule;
    const {TESSDATA_RUNTIME_DATA_ENTRY: source} = runtimeManifestModule;
    return {
        source: {bytes: source.archiveBytes, sha256: source.archiveSha256},
        models: BUNDLED_OCR_LANGUAGE_CODES.map((code) => ({
            path: `resources/${source.resourceRoot}/${code}.traineddata`,
            bytes: OCR_LANGUAGE_MODEL_BYTES[code],
            sha256: OCR_LANGUAGE_MODEL_SHA256[code],
        })),
    };
}

/** @param {string} root */
export function checkoutIdentity(root, ref = 'HEAD') {
    return {
        commit: command(root, 'git', ['rev-parse', '--verify', `${ref}^{commit}`]),
        tree: command(root, 'git', ['rev-parse', '--verify', `${ref}^{tree}`]),
    };
}

/** @param {ITransferProducer} producer @param {TTransferKind} kind */
function validProducer(producer, kind) {
    return (
        producer?.repository === TRANSFER_REPOSITORY &&
        producer.workflow === WORKFLOWS[kind] &&
        POSITIVE_INTEGER.test(producer.runId) &&
        POSITIVE_INTEGER.test(producer.attempt)
    );
}

/** @param {string} root @param {ITransferManifest} manifest */
function assertWasmFiles(root, manifest) {
    const files = new Map(manifest.files.map((entry) => [entry.path, entry]));
    for (const relative of transferWasmPaths(manifest.kind)) {
        if (!isDeepStrictEqual(files.get(relative), fileEntry(root, relative))) {
            throw new Error(`Missing or stale transferred WASM member: ${relative}`);
        }
    }
    for (const pin of PREBUILT_WASM_FILES) {
        for (const relative of getPrebuiltWasmPublicPaths(pin)) {
            const file = files.get(relative);
            if (file?.sha256 !== pin.sha256 || file.bytes !== pin.bytes) {
                throw new Error(`Transferred prebuilt WASM does not match its pin: ${relative}`);
            }
        }
    }
    const records = readJson(root, RECEIPT);
    if (!isDeepStrictEqual(records, manifest.buildIds)) {
        throw new Error('Transferred Cargo WASM build IDs do not match their producer receipt');
    }
    for (const {id, publicRelativePath} of WASM_ARTIFACTS) {
        const record = records?.[id];
        if (
            typeof record?.buildId !== 'string' ||
            !SHA256.test(record.buildId) ||
            record.sha256 !== files.get(publicRelativePath)?.sha256
        ) {
            throw new Error(`Transferred Cargo WASM stage record does not match ${publicRelativePath}`);
        }
    }
}

/** @param {string} root */
export function assertTransferredWasm(root) {
    assertWasmFiles(root, readJson(root, VERIFIED_WASM_RECEIPT));
}

/** @param {string} sourceRoot @param {string} outputRoot */
export function assertTransferredWasmOutput(sourceRoot, outputRoot) {
    const manifest = /** @type {ITransferManifest} */ (readJson(sourceRoot, VERIFIED_WASM_RECEIPT));
    const files = new Map(manifest.files.map((entry) => [entry.path, entry]));
    const cohorts = browserWasmCohorts((sourcePath) => {
        const entry = files.get(sourcePath);
        if (!entry) {
            throw new Error(`Transfer receipt is missing browser WASM source: ${sourcePath}`);
        }
        return entry.sha256;
    });
    for (const {members} of cohorts) {
        for (const {key, sha256, sourcePath} of members) {
            if (fileEntry(outputRoot, key).sha256 !== sha256) {
                throw new Error(`Build changed transferred WASM: ${sourcePath} (${key})`);
            }
        }
    }
}

/** @param {ITransferManifest} manifest @param {IExpectedTransfer} expected @param {ITransferOcr | null} ocr @param {string | null} activePdf */
function assertManifest(manifest, expected, ocr, activePdf) {
    const {kind, commit, tree, tag, producer, sourceArchive, recipe, abi, files} = manifest;
    if (
        manifest.schemaVersion !== 1 ||
        kind !== expected.kind ||
        !SHA.test(commit) ||
        (expected.commits && !expected.commits.includes(commit)) ||
        !SHA.test(tree) ||
        tree !== expected.tree ||
        tag !== expected.tag ||
        manifest.version !== (tag?.slice(1) ?? null) ||
        !validProducer(producer, kind) ||
        (expected.runId && producer.runId !== expected.runId) ||
        (expected.attempt && producer.attempt !== expected.attempt)
    ) {
        throw new Error('Transfer manifest does not match the expected checkout, release tag or producer run');
    }
    if (
        !isDeepStrictEqual(recipe, WASM_ARTIFACTS) ||
        !isDeepStrictEqual(abi, REQUIRED_WEB_WASM_ASSETS) ||
        !manifest.toolchain?.rustc ||
        !manifest.toolchain?.cargo ||
        !isDeepStrictEqual(sourceArchive, ocr?.source ?? null)
    ) {
        throw new Error('Transfer manifest has a different WASM recipe, ABI, toolchain or OCR source archive');
    }
    if (!Array.isArray(files)) {
        throw new Error('Transfer manifest has no file list');
    }
    const required = new Set([
        ...transferWasmPaths(kind),
        ...(ocr
            ? [
                  ...ocr.models.map((model) => model.path),
                  ...RELEASE_ENTRYPOINTS,
                  `${DESKTOP_RENDERER}pdf/assets.json`,
                  `${DESKTOP_RENDERER}pdf/${activePdf}/pdf.worker.min.mjs`,
              ]
            : []),
    ]);
    const seen = new Set();
    for (const entry of files) {
        const relative = entry.path;
        const key = typeof relative === 'string' ? relative.toLowerCase() : '';
        if (
            !key ||
            !memberPath(relative) ||
            seen.has(key) ||
            (!required.has(relative) && !(ocr && isReleaseOutput(relative, activePdf))) ||
            !Number.isSafeInteger(entry.bytes) ||
            entry.bytes <= 0 ||
            !SHA256.test(entry.sha256)
        ) {
            throw new Error(`Invalid or duplicate transfer member: ${relative}`);
        }
        seen.add(key);
        required.delete(relative);
    }
    if (required.size > 0) {
        throw new Error(`Transfer is missing required members: ${[...required].join(', ')}`);
    }
    for (const model of ocr?.models ?? []) {
        if (
            !isDeepStrictEqual(
                model,
                files.find((entry) => entry.path === model.path),
            )
        ) {
            throw new Error(`Bundled OCR model differs from its pin: ${model.path}`);
        }
    }
}

/** @param {ITransferAttestation[]} attestations @param {ITransferManifest} manifest @param {string} archiveDigest @param {string[]} [requiredSourceRefs] */
function assertAttestedProducer(attestations, manifest, archiveDigest, requiredSourceRefs) {
    const {repository, runId, attempt} = manifest.producer;
    // The run's last job attests, so its attempt can follow the producer's
    // after "Re-run failed jobs"; it can never precede it.
    const runAttempts = `https://github.com/${repository}/actions/runs/${runId}/attempts/`;
    /** @param {string} uri */
    function attestedByProducerRun(uri) {
        const invocationAttempt = uri.startsWith(runAttempts) ? uri.slice(runAttempts.length) : '';
        return POSITIVE_INTEGER.test(invocationAttempt) && POSITIVE_INTEGER.test(attempt) && Number(invocationAttempt) >= Number(attempt);
    }
    const matches = attestations.some(({verificationResult}) => {
        const {signature, statement} = verificationResult;
        const certificate = signature.certificate;
        return (
            attestedByProducerRun(certificate.runInvocationURI) &&
            (!requiredSourceRefs || requiredSourceRefs.includes(certificate.sourceRepositoryRef ?? '')) &&
            (manifest.kind !== 'browser' || certificate.sourceRepositoryDigest === manifest.commit) &&
            statement.subject.some(({digest}) => digest.sha256 === archiveDigest)
        );
    });
    if (!matches) {
        throw new Error('No verified build provenance matches the transfer digest and producer invocation');
    }
}

/** @param {string} root @param {string} archive @param {TTransferKind} kind @param {string | null} tag */
export async function packWasmTransfer(root, archive, kind, tag = null) {
    const {assertWasmAsset} =
        /** @type {{assertWasmAsset: (root: string, label: string, asset: (typeof REQUIRED_WEB_WASM_ASSETS)[number]) => Promise<unknown>}} */ (
            await import(new URL('./check-web-deploy-assets.mjs', import.meta.url).href)
        );
    for (const asset of REQUIRED_WEB_WASM_ASSETS) {
        await assertWasmAsset(path.join(root, 'public'), 'Transfer producer', asset);
    }
    const identity = checkoutIdentity(root);
    const ocr = kind === 'release' ? await bundledOcr() : null;
    const activePdf = ocr ? readJson(root, 'public/pdf/assets.json')[0] : null;
    const files = [
        ...transferWasmPaths(kind),
        ...(ocr
            ? [...ocr.models.map((model) => model.path), ...RELEASE_ROOTS.flatMap((dir) => releaseOutputPaths(root, dir, activePdf))]
            : []),
    ]
        .sort()
        .map((relative) => fileEntry(root, relative));
    const manifest = /** @type {ITransferManifest} */ ({
        schemaVersion: 1,
        kind,
        ...identity,
        tag,
        version: tag?.slice(1) ?? null,
        producer: {
            repository: process.env.GITHUB_REPOSITORY ?? '',
            workflow: WORKFLOWS[kind],
            runId: process.env.GITHUB_RUN_ID ?? '',
            attempt: process.env.GITHUB_RUN_ATTEMPT ?? '',
        },
        toolchain: {rustc: command(root, 'rustc', ['-vV']), cargo: command(root, 'cargo', ['-V'])},
        recipe: WASM_ARTIFACTS,
        abi: REQUIRED_WEB_WASM_ASSETS,
        buildIds: readJson(root, RECEIPT),
        sourceArchive: ocr?.source ?? null,
        files,
    });
    assertManifest(manifest, {kind, commits: [identity.commit], tree: identity.tree, tag}, ocr, activePdf);
    assertWasmFiles(root, manifest);
    const scratch = mkdtempSync(path.join(tmpdir(), 'evb-wasm-pack-'));
    try {
        writeFileSync(path.join(scratch, MANIFEST), `${JSON.stringify(manifest, null, 2)}\n`);
        command(path.dirname(path.resolve(archive)), 'tar', ['-cf', path.basename(archive), '-C', scratch, MANIFEST]);
        command(
            path.dirname(path.resolve(archive)),
            'tar',
            ['-rf', path.basename(archive), '-C', path.resolve(root), '--no-recursion', '-T', '-'],
            {
                input: `${files.map((file) => file.path).join('\n')}\n`,
            },
        );
    } finally {
        rmSync(scratch, {recursive: true, force: true});
    }
}

/**
 * Restores a sealed transfer. With `expected.archiveSha256`, the transfer
 * comes from the same run and the producer job's digest output pins it;
 * otherwise its build provenance must verify. Both modes check the manifest,
 * file set, member digests and WASM pins.
 *
 * @param {IRestoreTransferOptions} options
 */
export async function restoreWasmTransfer({
    archive,
    destination,
    expected,
    desktop = false,
    verify = (file, workflow) =>
        JSON.parse(
            command(destination, 'gh', [
                'attestation',
                'verify',
                file,
                '--repo',
                TRANSFER_REPOSITORY,
                '--signer-workflow',
                `${TRANSFER_REPOSITORY}/.github/workflows/${workflow}`,
                '--deny-self-hosted-runners',
                '--format',
                'json',
            ]),
        ),
}) {
    const archiveBytes = readFileSync(archive);
    const archiveDigest = createHash('sha256').update(archiveBytes).digest('hex');
    const pinnedDigest = expected.archiveSha256;
    if (pinnedDigest) {
        if (!expected.runId || !expected.attempt) {
            throw new Error('Digest-pinned transfer requires expected producer run and attempt');
        }
        if (!SHA256.test(pinnedDigest) || pinnedDigest !== archiveDigest) {
            throw new Error('Transfer archive digest differs from its producer job output');
        }
    }
    const attestations = pinnedDigest ? null : verify(path.resolve(archive), WORKFLOWS[expected.kind]);
    const names = command(destination, 'tar', ['-tf', '-'], {input: archiveBytes}).split(/\r?\n/u);
    const modes = command(destination, 'tar', ['-tvf', '-'], {input: archiveBytes}).split(/\r?\n/u);
    if (
        names.length !== modes.length ||
        modes.some((line) => !line.startsWith('-')) ||
        names.some((name) => !memberPath(name)) ||
        new Set(names).size !== names.length ||
        !names.includes(MANIFEST)
    ) {
        throw new Error('Transfer archive must contain unique regular files at safe relative paths');
    }
    const manifest = /** @type {ITransferManifest} */ (
        JSON.parse(command(destination, 'tar', ['-xOf', '-', MANIFEST], {input: archiveBytes}))
    );
    if (attestations) {
        assertAttestedProducer(attestations, manifest, archiveDigest, expected.sourceRefs);
    }
    const ocr = expected.kind === 'release' ? await bundledOcr() : null;
    /** @type {string | null} */
    let activePdf = null;
    if (ocr) {
        const archivePdfManifest = `${DESKTOP_RENDERER}pdf/assets.json`;
        if (names.includes(archivePdfManifest)) {
            const parsed = JSON.parse(command(destination, 'tar', ['-xOf', '-', archivePdfManifest], {input: archiveBytes}));
            const candidate = Array.isArray(parsed) ? parsed[0] : null;
            if (typeof candidate === 'string' && SHA256.test(candidate)) {
                activePdf = candidate;
            }
        }
        if (activePdf === null && existsSync(path.join(destination, 'public/pdf/assets.json'))) {
            const parsed = readJson(destination, 'public/pdf/assets.json');
            activePdf = Array.isArray(parsed) && typeof parsed[0] === 'string' ? parsed[0] : null;
        }
    }
    assertManifest(manifest, expected, ocr, activePdf);
    const paths = manifest.files.map((entry) => entry.path);
    if (!isDeepStrictEqual(names.toSorted(), [...paths, MANIFEST].sort())) {
        throw new Error('Transfer archive file set differs from its manifest');
    }

    const scratch = mkdtempSync(path.join(tmpdir(), 'evb-wasm-restore-'));
    try {
        command(scratch, 'tar', ['-xf', '-', '--no-same-owner', '--no-same-permissions'], {input: archiveBytes});
        for (const entry of manifest.files) {
            if (!isDeepStrictEqual(fileEntry(scratch, entry.path), entry)) {
                throw new Error(`Transfer member digest or size differs: ${entry.path}`);
            }
        }
        assertWasmFiles(scratch, manifest);
        /** @param {string} relative */
        function stage(relative, targetRelative = relative) {
            const target = path.join(destination, targetRelative);
            mkdirSync(path.dirname(target), {recursive: true});
            copyFileSync(path.join(scratch, relative), target);
        }
        for (const relative of paths) {
            stage(relative);
        }
        if (desktop || expected.kind === 'release') {
            for (const artifact of WASM_ARTIFACTS) {
                if (artifact.desktopRelativePath) {
                    stage(artifact.publicRelativePath, artifact.desktopRelativePath);
                }
            }
        }
        writeFileSync(path.join(destination, VERIFIED_WASM_RECEIPT), `${JSON.stringify(manifest)}\n`);
        return manifest;
    } finally {
        rmSync(scratch, {recursive: true, force: true});
    }
}
