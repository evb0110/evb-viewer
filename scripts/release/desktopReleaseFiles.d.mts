export const windowsFloor: string;

export const nativeMarkerFile: string;

export const shippedUpdaterLimits: {
    readonly landingBytes: number;
    readonly releaseRecordBytes: number;
    readonly feedBytes: number;
    readonly artifactBytes: number;
};

export function assertDesktopAssetSize(name: string, size: number): void;

export function assertReleaseRecordSize(label: string, record: string | Uint8Array): void;

export function macOnlyMarker(version: string, commit: string, common: string): string;

export function nativeMarker(version: string, commit: string): string;

export function readDesktopFeed(name: string, text: string, version: string): { url: string; sha512: string; size: number };
