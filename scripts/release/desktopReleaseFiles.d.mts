export type TDesktopApp = 'electron' | 'native';

export const windowsFloor: string;

export function builtDesktopApp(version: string, files: readonly string[]): TDesktopApp;

export function requiredDesktopFiles(version: string, app: TDesktopApp, signedMac?: boolean): string[];

export function optionalDesktopFiles(version: string, app: TDesktopApp): string[];

export function readDesktopFeed(
    name: string,
    text: string,
    version: string,
    app: TDesktopApp,
): { url: string; sha512: string; size: number }[];
