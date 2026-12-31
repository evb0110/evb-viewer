const NATIVE_RESOURCE_PLATFORMS = ['darwin', 'linux', 'win32'] as const;

const NATIVE_RESOURCE_ARCHES = ['x64', 'arm64'] as const;

export type TNativeResourcePlatform = (typeof NATIVE_RESOURCE_PLATFORMS)[number];
export type TNativeResourceArch = (typeof NATIVE_RESOURCE_ARCHES)[number];
export type TNativeResourcePlatformArch = `${TNativeResourcePlatform}-${TNativeResourceArch}`;

export const NATIVE_TOOL_RESOURCE_FAMILY_IDS = ['pdf-print-dialog', 'windows-job-launcher', 'evb-engine'] as const;

export type TNativeToolResourceFamilyId = (typeof NATIVE_TOOL_RESOURCE_FAMILY_IDS)[number];
type TGeneratedNativeToolResourceFamilyId = Exclude<TNativeToolResourceFamilyId, 'pdf-print-dialog'>;

export interface INativeResourceTarget {
    arch: TNativeResourceArch;
    exeSuffix: '' | '.exe';
    platform: TNativeResourcePlatform;
    platformArch: TNativeResourcePlatformArch;
}

export interface IGeneratedNativeToolResource {
    binaryName: string;
    crateName: string;
    familyId: TGeneratedNativeToolResourceFamilyId;
    stagingName: string;
}

export const NATIVE_RESOURCE_PLATFORM_ARCHES: readonly TNativeResourcePlatformArch[] = [
    'darwin-arm64',
    'linux-x64',
    'linux-arm64',
    'win32-x64',
    'win32-arm64',
];

const NATIVE_TOOLS = [
    {
        crateName: 'windows-job-launcher',
        binaryName: 'evb-windows-job-launcher',
    },
    {
        crateName: 'evb-engine',
        binaryName: 'evb-engine',
    },
] as const satisfies ReadonlyArray<{
    readonly binaryName: string;
    readonly crateName: TGeneratedNativeToolResourceFamilyId;
}>;

export const GENERATED_NATIVE_TOOL_RESOURCES = NATIVE_TOOLS.map((tool) => ({
    binaryName: tool.binaryName,
    crateName: tool.crateName,
    familyId: tool.crateName,
    stagingName: tool.crateName,
})) satisfies readonly IGeneratedNativeToolResource[];

export function getGeneratedNativeToolResource(toolId: string) {
    const resource = GENERATED_NATIVE_TOOL_RESOURCES.find((tool) => tool.familyId === toolId);
    if (!resource) {
        throw new Error(`Unknown generated native tool: ${toolId}`);
    }
    return resource;
}

export function isNativeResourcePlatform(value: string): value is TNativeResourcePlatform {
    return (NATIVE_RESOURCE_PLATFORMS as readonly string[]).includes(value);
}

export function isNativeResourceArch(value: string): value is TNativeResourceArch {
    return (NATIVE_RESOURCE_ARCHES as readonly string[]).includes(value);
}

function getNativeExecutableSuffix(platform: TNativeResourcePlatform) {
    return platform === 'win32' ? '.exe' : '';
}

export function parseNativeResourcePlatformArch(tag: string): INativeResourceTarget {
    const segments = tag.split('-');
    const platform = segments[0];
    const arch = segments[1];

    if (segments.length !== 2 || !platform || !arch) {
        throw new Error(`Unsupported native resource platform/arch tag: ${tag}`);
    }
    if (!isNativeResourcePlatform(platform)) {
        throw new Error(`Unsupported native resource platform in tag: ${tag}`);
    }
    if (!isNativeResourceArch(arch)) {
        throw new Error(`Unsupported native resource architecture in tag: ${tag}`);
    }

    return {
        arch,
        exeSuffix: getNativeExecutableSuffix(platform),
        platform,
        platformArch: `${platform}-${arch}`,
    };
}
