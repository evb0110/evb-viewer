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

/** A width and height in device-independent pixels: a content area or a display's work area. */
export interface IHostWindowSize {
    width: number;
    height: number;
}

/** Native placement of the window: fullscreen and maximized both override its own size. */
export interface IHostWindowState {
    fullScreen: boolean;
    maximized: boolean;
    supported: boolean;
    /** The native content size the window reached, where the host can tell. */
    contentSize?: IHostWindowSize;
    /** The work area of the display the window is on, which bounds its size. */
    workAreaSize?: IHostWindowSize;
}

export interface IHostCapability {
    getEnvironment: () => Promise<IHostEnvironmentSnapshot>;
    getZenModeState: () => Promise<IHostZenModeState>;
    setZenMode: (active: boolean) => Promise<IHostZenModeState>;
    restoreNormalWindow: (size?: IHostWindowSize) => Promise<IHostWindowState>;
    onEnvironmentChange: (callback: (payload: IHostEnvironmentSnapshot) => void) => () => void;
    onZenModeChange: (callback: (payload: IHostZenModeState) => void) => () => void;
    onWheelScrollSequenceChange: (callback: (payload: 'begin' | 'end') => void) => () => void;
}

export type { IHostResourceProfileSnapshot, THostMemoryPressureLevel };
