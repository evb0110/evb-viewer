import type { IDebugLogEntry, IRendererLogEntry, TMenuEventUnsubscribe } from '@contracts/electronApiCommon';
import type { ISettingsRecoveryNotice, TSettingsSavePatch } from '@contracts/settings';
import type { ISettingsData } from '@contracts/shared';

export interface ISettingsCapability {
    get: () => Promise<ISettingsData>;
    getRecoveryNotice: () => Promise<ISettingsRecoveryNotice | null>;
    save: (patch: TSettingsSavePatch) => Promise<void>;
    onChanged: (callback: (payload: ISettingsData) => void) => () => void;
    getDebugLogs: () => Promise<IDebugLogEntry[]>;
    onDebugLog: (callback: (entry: IDebugLogEntry) => void) => TMenuEventUnsubscribe;
    rendererLog: (entry: IRendererLogEntry) => void;
}
