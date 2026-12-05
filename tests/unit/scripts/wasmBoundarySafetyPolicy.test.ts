import {execFileSync} from 'node:child_process';
import {existsSync} from 'node:fs';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createNativeWasmThreadImports} from '@contracts/nativeWasmThreadHost';
import {PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} from '@contracts/pdfImageCombineHostAbi';
import {getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, REQUIRED_WEB_WASM_ASSETS, WASM_ARTIFACTS} from '@scripts/wasm-artifacts.mjs';
import {describe, expect, it} from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const {
    RAW_WASM_INSTANTIATION_OWNERS,
    WASM_DEADLINE_LOADER_OWNERS,
}: {
    RAW_WASM_INSTANTIATION_OWNERS: ReadonlySet<string>;
    WASM_DEADLINE_LOADER_OWNERS: ReadonlySet<string>;
} = await import(new URL('../../../oxlint-plugin-invariants.mjs', import.meta.url).href);

interface ICargoMetadata {
    workspace_members: string[];
    packages: {
        id: string;
        name: string;
        targets: {kind: string[]}[];
    }[];
}

function declaredImportKeys(fileName: string) {
    return WASM_ARTIFACTS.find((artifact) => artifact.publicRelativePath === `public/wasm/${fileName}`)
        ?.abi.imports.map(({module, name}) => `${module}.${name}`)
        .sort();
}

describe('WASM boundary safety policy', () => {
    it('registers every workspace cdylib and deploys every registered artifact', () => {
        const metadata: ICargoMetadata = JSON.parse(
            execFileSync('cargo', ['metadata', '--manifest-path', 'native/Cargo.toml', '--no-deps', '--format-version', '1'], {
                cwd: repoRoot,
                encoding: 'utf8',
            }),
        );
        const workspaceMembers = new Set(metadata.workspace_members);
        const registeredPackages = new Set(WASM_ARTIFACTS.map(({packageName}) => packageName));
        const unregistered = metadata.packages
            .filter(({id, targets}) => workspaceMembers.has(id) && targets.some(({kind}) => kind.includes('cdylib')))
            .map(({name}) => name)
            .filter((name) => !registeredPackages.has(name));
        expect(unregistered, 'Workspace cdylibs missing from WASM_ARTIFACTS').toEqual([]);

        const deployedPaths = new Set(REQUIRED_WEB_WASM_ASSETS.map(({relativePath}) => `public/${relativePath}`));
        const undeployed = WASM_ARTIFACTS.map(({publicRelativePath}) => publicRelativePath).filter((path) => !deployedPaths.has(path));
        expect(undeployed, 'WASM_ARTIFACTS missing from REQUIRED_WEB_WASM_ASSETS').toEqual([]);
    });

    it('matches threaded scan cleanup imports to the shared host shim', () => {
        const imports = createNativeWasmThreadImports({
            memory: new WebAssembly.Memory({initial: 1, maximum: 1, shared: true}),
            spawnThread: () => -1,
            writeOutput: () => {},
            onProgress: () => {},
        });
        const keys = Object.entries(imports).flatMap(([module, members]) => Object.keys(members).map((name) => `${module}.${name}`));
        expect(declaredImportKeys('evb-scan-cleanup-threads.wasm')).toEqual(keys.sort());
    });

    it('matches PDF image combine imports to the host contract', () => {
        expect(declaredImportKeys(PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME)).toEqual(
            PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES.map((name) => `evb_host.${name}`).sort(),
        );
    });

    it('declares the complete ABI of each first-party artifact and web asset', () => {
        const prebuiltPaths = new Set(PREBUILT_WASM_FILES.flatMap(getPrebuiltWasmPublicPaths));
        const entries = [
            ...WASM_ARTIFACTS.map(({publicRelativePath, abi}) => ({label: `WASM_ARTIFACTS ${publicRelativePath}`, abi})),
            ...REQUIRED_WEB_WASM_ASSETS.filter(({relativePath}) => !prebuiltPaths.has(`public/${relativePath}`)).map(
                ({relativePath, abi}) => ({label: `REQUIRED_WEB_WASM_ASSETS ${relativePath}`, abi}),
            ),
        ];
        for (const {label, abi} of entries) {
            expect(abi, label).toMatchObject({
                exports: {memory: {kind: 'memory'}},
                imports: expect.any(Array),
                memory: {shared: expect.any(Boolean), memory64: expect.any(Boolean)},
            });
            expect(['defined', 'imported'], label).toContain(abi?.memory.direction);
            expect(abi?.exports.evb_wasm_request_allocation_abi_version, label).toEqual({kind: 'func', params: [], results: ['i32']});
        }
    });

    it('names existing gateway files in both lint allowlists', () => {
        const missing = [...RAW_WASM_INSTANTIATION_OWNERS, ...WASM_DEADLINE_LOADER_OWNERS].filter(
            (fileName) => !existsSync(join(repoRoot, fileName)),
        );
        expect(missing).toEqual([]);
    });
});
