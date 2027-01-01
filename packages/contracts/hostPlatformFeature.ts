import type { IHostResourceProfileSnapshot, THostMemoryPressureLevel } from '@contracts/hostResourceProfile';

export type THostPlatform = 'darwin' | 'win32' | 'linux';

export interface IHostEnvironmentSnapshot {
    platform: THostPlatform;
    osScaleFactor: number;
}

export interface IHostZenModeState {
    active: boolean;
    supported: boolean;
}

export interface IHostCapability {
    getEnvironment: () => Promise<IHostEnvironmentSnapshot>;
    getZenModeState: () => Promise<IHostZenModeState>;
    setZenMode: (active: boolean) => Promise<IHostZenModeState>;
    onEnvironmentChange: (callback: (payload: IHostEnvironmentSnapshot) => void) => () => void;
    onZenModeChange: (callback: (payload: IHostZenModeState) => void) => () => void;
}

export type { IHostResourceProfileSnapshot, THostMemoryPressureLevel };
