import type { TReleaseChannel } from './releaseChannels.mjs';

export const ANDROID_NIGHTLY_SLOT_COUNT: 9;
export function androidNightlyVersionCode(version: string): number;
export function androidVersionCode(version: string, drill?: boolean, channel?: TReleaseChannel): number;
export function androidReleaseNames(version: string): {
    apk: string;
    manifest: string;
    signature: string;
    zip: string;
    provenance: string;
};
