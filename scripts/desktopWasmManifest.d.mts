import type { TDesktopWasmRole } from '../packages/node-runtime/verifiedWasmLoader';

type TDesktopWasmPins = Partial<Record<TDesktopWasmRole, string>>;

export function readDesktopWasmPins(root: string): TDesktopWasmPins;

export function desktopWasmDefines(root: string, pins?: TDesktopWasmPins): Record<string, string>;

export function readDesktopWasmManifest(root: string, options?: { allowMissing?: boolean }): TDesktopWasmPins;

export function assertPackagedDesktopWasm(asarPath: string, manifest: TDesktopWasmPins, asar: typeof import('@electron/asar')): void;

export function assertPackagedBrowserWasmAliases(
    asarPath: string,
    projectRoot: string,
    asar: Pick<typeof import('@electron/asar'), 'extractFile'>,
): void;
