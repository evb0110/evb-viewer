import { describe, expect, it } from 'vitest';
import { renderElectronBuilderResources } from '@scripts/generateElectronBuilderResources';
import {
    GENERATED_NATIVE_TOOL_RESOURCES,
    NATIVE_RESOURCE_PLATFORM_ARCHES,
    NATIVE_TOOL_RESOURCE_FAMILY_IDS,
    parseNativeResourcePlatformArch,
} from '@scripts/nativeResourceManifest';

describe('native resource manifest', () => {
    it('omits deleted tool families and includes maintained Rust binaries across platforms in Electron Builder extraResources', () => {
        expect(NATIVE_TOOL_RESOURCE_FAMILY_IDS).toEqual(['pdf-print-dialog', 'windows-job-launcher', 'evb-engine']);
        expect(GENERATED_NATIVE_TOOL_RESOURCES.map(({ binaryName, crateName, familyId }) => ({ binaryName, crateName, familyId }))).toEqual(
            [
                { binaryName: 'evb-windows-job-launcher', crateName: 'windows-job-launcher', familyId: 'windows-job-launcher' },
                { binaryName: 'evb-engine', crateName: 'evb-engine', familyId: 'evb-engine' },
            ],
        );
        const renderedResources = renderElectronBuilderResources();
        for (const removed of ['poppler', 'scan-cleanup', 'pdf-page-ops', 'pdf-image-combine', 'evb-raster-io']) {
            expect(renderedResources).not.toContain(removed);
        }
        expect(renderedResources).toContain('.tmp/pdf-print-dialog/darwin-${arch}');
        expect(renderedResources).not.toContain('.tmp/pdf-print-dialog/linux-${arch}');
        expect(renderedResources).not.toContain('.tmp/pdf-print-dialog/win32-${arch}');
        expect(renderedResources).toContain('.tmp/evb-engine/darwin-${arch}');
        expect(renderedResources).toContain('.tmp/evb-engine/linux-${arch}');
        expect(renderedResources).toContain('.tmp/evb-engine/win32-${arch}');
        expect(renderedResources).toContain('.tmp/windows-job-launcher/win32-${arch}');
    });

    it('parses every supported platform/arch tag with executable suffix and rejects invalid tags', () => {
        expect(NATIVE_RESOURCE_PLATFORM_ARCHES).toEqual([
            'darwin-x64',
            'darwin-arm64',
            'linux-x64',
            'linux-arm64',
            'win32-x64',
            'win32-arm64',
        ]);
        for (const tag of NATIVE_RESOURCE_PLATFORM_ARCHES) {
            const parsed = parseNativeResourcePlatformArch(tag);
            expect(parsed.platformArch).toBe(tag);
            expect(parsed.exeSuffix).toBe(tag.startsWith('win32-') ? '.exe' : '');
        }
        expect(() => parseNativeResourcePlatformArch('linux')).toThrow(/Unsupported native resource platform\/arch tag/u);
        expect(() => parseNativeResourcePlatformArch('freebsd-x64')).toThrow(/Unsupported native resource platform/u);
        expect(() => parseNativeResourcePlatformArch('linux-ia32')).toThrow(/Unsupported native resource architecture/u);
    });
});
