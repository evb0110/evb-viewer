import { AGENT_PLATFORM_FEATURE } from '@contracts/agentPlatformFeature';
import { DJVU_PLATFORM_FEATURE } from '@contracts/djvuPlatformFeature';
import { DOCUMENT_PLATFORM_FEATURES } from '@contracts/documentsPlatformFeature';
import { HOST_PLATFORM_FEATURE } from '@contracts/hostPlatformFeature';
import { OCR_PLATFORM_FEATURE } from '@contracts/ocrPlatformFeature';
import { SCAN_CLEANUP_PLATFORM_FEATURE } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import { IMAGE_EXPORT_PLATFORM_FEATURE } from '@contracts/imageExportPlatformFeature';
import { PAGE_OPS_PLATFORM_FEATURE } from '@contracts/pageOpsPlatformFeature';
import { SYSTEM_PLATFORM_FEATURE } from '@contracts/systemPlatformFeature';
import { UPDATES_PLATFORM_FEATURE } from '@contracts/updatesPlatformFeature';
import { WINDOW_TABS_PLATFORM_FEATURE } from '@contracts/windowTabsPlatformFeature';
import type { IPlatformApiDescriptor } from '@contracts/platformDescriptorTypes';
import { SEARCH_PLATFORM_FEATURE } from '@contracts/searchPlatformFeature';
import { SETTINGS_PLATFORM_FEATURE } from '@contracts/settingsPlatformFeature';
import { SHELL_PLATFORM_FEATURE } from '@contracts/shellPlatformFeature';

export type {
    TPlatformMethodKind,
    TBrowserPlatformLazyMode,
    IPlatformMethodDescriptor,
    IPlatformApiDescriptor,
} from '@contracts/platformDescriptorTypes';

export const PLATFORM_FEATURE_REGISTRY = [
    ...DOCUMENT_PLATFORM_FEATURES,
    AGENT_PLATFORM_FEATURE,
    SEARCH_PLATFORM_FEATURE,
    DJVU_PLATFORM_FEATURE,
    OCR_PLATFORM_FEATURE,
    SCAN_CLEANUP_PLATFORM_FEATURE,
    IMAGE_EXPORT_PLATFORM_FEATURE,
    PAGE_OPS_PLATFORM_FEATURE,
    SETTINGS_PLATFORM_FEATURE,
    SHELL_PLATFORM_FEATURE,
    UPDATES_PLATFORM_FEATURE,
    HOST_PLATFORM_FEATURE,
    SYSTEM_PLATFORM_FEATURE,
    WINDOW_TABS_PLATFORM_FEATURE,
] as const;

/** Each registered feature under its transport key, for preload clients typed without importing schemas. */
export type TPlatformFeatureByKey = {
    [TFeature in (typeof PLATFORM_FEATURE_REGISTRY)[number] as TFeature['key']]: TFeature;
};

export const PLATFORM_API_DESCRIPTOR: IPlatformApiDescriptor = {
    methods: PLATFORM_FEATURE_REGISTRY.flatMap((feature) => feature.platformDescriptors.methods),
};

export function getPlatformMethodDescriptor(path: readonly string[]) {
    const formattedPath = path.join('.');
    return PLATFORM_API_DESCRIPTOR.methods.find((descriptor) => descriptor.path.join('.') === formattedPath);
}
