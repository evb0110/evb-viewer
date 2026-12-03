import {createRequire} from 'node:module';
import {resolve} from 'node:path';
import {describe, expect, it} from 'vitest';
import {renderElectronBuilderResources} from '@scripts/generateElectronBuilderResources';
import {
    GENERATED_NATIVE_TOOL_RESOURCES,
    getGeneratedNativeToolResource,
    NATIVE_RESOURCE_PLATFORM_ARCHES,
    NATIVE_TOOL_RESOURCE_FAMILIES,
    parseNativeResourcePlatformArch,
} from '@scripts/nativeResourceManifest';

const requireScript = createRequire(import.meta.url);
const {renderPackagedEntries} = requireScript(resolve(process.cwd(), 'scripts/release/generated-release-targets.cjs')) as {
    renderPackagedEntries: (tag: string) => string;
};

describe('native resource manifest', () => {
    it('enumerates supported resource target tags', () => {
        expect(NATIVE_RESOURCE_PLATFORM_ARCHES).toEqual([
            'darwin-x64',
            'darwin-arm64',
            'linux-x64',
            'linux-arm64',
            'win32-x64',
            'win32-arm64',
        ]);
    });

    it('keeps generated native tools attached to package resource families', () => {
        const familyIds = new Set(NATIVE_TOOL_RESOURCE_FAMILIES.map((family) => family.id));
        expect(GENERATED_NATIVE_TOOL_RESOURCES.map((tool) => tool.familyId)).toEqual(['windows-job-launcher']);
        expect(familyIds).toEqual(new Set(['pdf-print-dialog', 'windows-job-launcher']));
        expect(familyIds.has('poppler' as never)).toBe(false);
        expect(familyIds.has('scan-cleanup' as never)).toBe(false);
        expect(familyIds.has('pdf-image-combine' as never)).toBe(false);
        for (const tool of GENERATED_NATIVE_TOOL_RESOURCES) {
            expect(familyIds.has(tool.familyId)).toBe(true);
        }
        const supervisorFamily = NATIVE_TOOL_RESOURCE_FAMILIES.find((family) => family.id === 'windows-job-launcher');
        expect(supervisorFamily?.packagedEntries).toEqual([expect.objectContaining({id: 'evb-windows-job-launcher'})]);
        expect(supervisorFamily?.packagedEntries[0]?.platforms).toBeUndefined();

        expect(
            NATIVE_TOOL_RESOURCE_FAMILIES.filter((family) =>
                GENERATED_NATIVE_TOOL_RESOURCES.some((tool) => tool.familyId === family.id),
            ).map((family) => family.sourceRootSegments.join('/')),
        ).toEqual(['.tmp/windows-job-launcher']);
    });

    it('resolves generated build tools from the canonical resource rows and omits retired tools', () => {
        expect(getGeneratedNativeToolResource('windows-job-launcher')).toMatchObject({
            binaryName: 'evb-windows-job-launcher',
            crateName: 'windows-job-launcher',
            stagingName: 'windows-job-launcher',
        });
        expect(() => getGeneratedNativeToolResource('scan-cleanup')).toThrow('Unknown generated native tool: scan-cleanup');
        expect(() => getGeneratedNativeToolResource('pdf-image-combine')).toThrow('Unknown generated native tool: pdf-image-combine');
        expect(() => getGeneratedNativeToolResource('not-a-tool')).toThrow('Unknown generated native tool: not-a-tool');
        for (const tag of NATIVE_RESOURCE_PLATFORM_ARCHES) {
            const target = parseNativeResourcePlatformArch(tag);
            const entries = renderPackagedEntries(target.platformArch).split('\n');
            expect(entries.some((row) => row.includes('poppler'))).toBe(false);
            expect(entries.some((row) => row.includes('scan-cleanup'))).toBe(false);
            expect(entries.some((row) => row.includes('pdf-image-combine'))).toBe(false);
        }
    });

    it('omits poppler and scan-cleanup from rendered Electron Builder extraResources', () => {
        const renderedResources = renderElectronBuilderResources();
        expect(renderedResources).not.toContain('poppler');
        expect(renderedResources).not.toContain('scan-cleanup');
        expect(renderedResources).toContain('.tmp/pdf-print-dialog/darwin-${arch}');
        expect(renderedResources).toContain('.tmp/windows-job-launcher/win32-${arch}');
    });
});
