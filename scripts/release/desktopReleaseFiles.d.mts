export type TDesktopApp = 'electron' | 'native';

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

export function macOnlyFiles(version: string): string[];

export function macOnlyMarker(version: string, commit: string, common: string): string;

export function nativeMarker(version: string, commit: string): string;

export function builtDesktopApp(version: string, files: readonly string[]): TDesktopApp;

export function requiredDesktopFiles(version: string, app: TDesktopApp, signedMac?: boolean): string[];

export function optionalDesktopFiles(version: string, app: TDesktopApp): string[];

export function readDesktopFeed(
    name: string,
    text: string,
    version: string,
    app: TDesktopApp,
): { url: string; sha512: string; size: number }[];
