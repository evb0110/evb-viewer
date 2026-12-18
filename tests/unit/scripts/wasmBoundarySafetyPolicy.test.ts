import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createNativeWasmThreadImports } from '@contracts/nativeWasmThreadHost';
import { getPrebuiltWasmPublicPaths, PREBUILT_WASM_FILES, REQUIRED_WEB_WASM_ASSETS, WASM_ARTIFACTS } from '@scripts/wasm-artifacts.mjs';
import { describe, expect, it } from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const {
    RAW_WASM_INSTANTIATION_OWNERS,
    WASM_DEADLINE_LOADER_OWNERS,
}: {
    RAW_WASM_INSTANTIATION_OWNERS: ReadonlySet<string>;
    WASM_DEADLINE_LOADER_OWNERS: ReadonlySet<string>;
} = await import(new URL('../../../oxlint-plugin-invariants.mjs', import.meta.url).href);

function stripTomlComments(source: string): string {
    return source
        .split('\n')
        .map((line) => line.replace(/#.*$/u, ''))
        .join('\n');
}

function readTomlSection(source: string, sectionName: string): string {
    const clean = stripTomlComments(source);
    const headerPattern = new RegExp(`^\\[${sectionName}\\]\\s*$`, 'mu');
    const match = headerPattern.exec(clean);
    if (!match) {
        return '';
    }
    const rest = clean.slice(match.index + match[0].length);
    const nextHeader = /^\[/mu.exec(rest);
    return nextHeader ? rest.slice(0, nextHeader.index) : rest;
}

function readTomlStringArray(section: string, key: string): string[] {
    const match = new RegExp(`^\\s*${key}\\s*=\\s*\\[([\\s\\S]*?)\\]`, 'mu').exec(section);
    if (!match) {
        return [];
    }
    return [...match[1]!.matchAll(/"([^"]+)"/gu)].map((entry) => entry[1]!);
}

function readWorkspaceCdylibPackages(): string[] {
    const workspaceToml = readFileSync(join(repoRoot, 'native/Cargo.toml'), 'utf8');
    const members = readTomlStringArray(readTomlSection(workspaceToml, 'workspace'), 'members');
    expect(members.length, 'Expected workspace members in native/Cargo.toml').toBeGreaterThan(0);

    const cdylibPackages: string[] = [];
    for (const member of members) {
        const manifest = readFileSync(join(repoRoot, 'native', member, 'Cargo.toml'), 'utf8');
        const crateTypes = readTomlStringArray(readTomlSection(manifest, 'lib'), 'crate-type');
        if (!crateTypes.includes('cdylib')) {
            continue;
        }
        const packageSection = readTomlSection(manifest, 'package');
        const nameMatch = /^\s*name\s*=\s*"([^"]+)"/mu.exec(packageSection);
        expect(nameMatch, `Missing [package] name in native/${member}/Cargo.toml`).not.toBeNull();
        cdylibPackages.push(nameMatch![1]!);
    }
    return cdylibPackages;
}

function declaredImportKeys(fileName: string) {
    return WASM_ARTIFACTS.find((artifact) => artifact.publicRelativePath === `public/wasm/${fileName}`)
        ?.abi.imports.map(({ module, name }) => `${module}.${name}`)
        .sort();
}

describe('WASM boundary safety policy', () => {
    it('registers every workspace cdylib and deploys every registered artifact', () => {
        const registeredPackages = new Set(WASM_ARTIFACTS.map(({ packageName }) => packageName));
        const cdylibPackages = readWorkspaceCdylibPackages();
        expect(cdylibPackages.length, 'Expected at least one workspace cdylib crate').toBeGreaterThan(0);
        const unregistered = cdylibPackages.filter((name) => !registeredPackages.has(name));
        expect(unregistered, 'Workspace cdylibs missing from WASM_ARTIFACTS').toEqual([]);

        const deployedPaths = new Set(REQUIRED_WEB_WASM_ASSETS.map(({ relativePath }) => `public/${relativePath}`));
        const undeployed = WASM_ARTIFACTS.map(({ publicRelativePath }) => publicRelativePath).filter((path) => !deployedPaths.has(path));
        expect(undeployed, 'WASM_ARTIFACTS missing from REQUIRED_WEB_WASM_ASSETS').toEqual([]);
    });

    it('matches threaded engine imports to the shared host shim', () => {
        const imports = createNativeWasmThreadImports({
            memory: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
            spawnThread: () => -1,
            writeOutput: () => {},
        });
        const keys = Object.entries(imports).flatMap(([module, members]) => Object.keys(members).map((name) => `${module}.${name}`));
        const fileImports = [
            'evb_host.evb_host_source_len',
            'evb_host.evb_host_source_read',
            'evb_host.evb_host_open',
            'evb_host.evb_host_write',
            'evb_host.evb_host_move',
            'evb_host.evb_host_progress',
        ];
        expect(declaredImportKeys('evb-engine-threads.wasm')).toEqual([...keys, ...fileImports].sort());
        expect(declaredImportKeys('evb-engine.wasm')).toEqual([...fileImports, 'env.evb_now_ms', 'evb_host.evb_host_random_fill'].sort());
    });

    it('declares the complete ABI of each first-party artifact and web asset', () => {
        const prebuiltPaths = new Set(PREBUILT_WASM_FILES.flatMap(getPrebuiltWasmPublicPaths));
        const entries = [
            ...WASM_ARTIFACTS.map(({ publicRelativePath, abi }) => ({ label: `WASM_ARTIFACTS ${publicRelativePath}`, abi })),
            ...REQUIRED_WEB_WASM_ASSETS.filter(({ relativePath }) => !prebuiltPaths.has(`public/${relativePath}`)).map(
                ({ relativePath, abi }) => ({ label: `REQUIRED_WEB_WASM_ASSETS ${relativePath}`, abi }),
            ),
        ];
        for (const { label, abi } of entries) {
            expect(abi, label).toMatchObject({
                exports: { memory: { kind: 'memory' } },
                imports: expect.any(Array),
                memory: { shared: expect.any(Boolean), memory64: expect.any(Boolean) },
            });
            expect(['defined', 'imported'], label).toContain(abi?.memory.direction);
            expect(abi?.exports.evb_wasm_request_allocation_abi_version, label).toEqual({ kind: 'func', params: [], results: ['i32'] });
        }
    });

    it('names existing gateway files in both lint allowlists', () => {
        const missing = [...RAW_WASM_INSTANTIATION_OWNERS, ...WASM_DEADLINE_LOADER_OWNERS].filter(
            (fileName) => !existsSync(join(repoRoot, fileName)),
        );
        expect(missing).toEqual([]);
    });
});
