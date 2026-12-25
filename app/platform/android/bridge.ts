import { registerPlugin, type PluginListenerHandle } from '@capacitor/core';
import { ANDROID_BRIDGE_METHODS, engineJobEvent } from '@contracts/androidBridge';
import { androidAppUpdateStatusSchema, type IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import * as v from 'valibot';

type TMethods = typeof ANDROID_BRIDGE_METHODS;
type TNativeShell = Record<keyof TMethods, (input: unknown) => Promise<unknown>> & {
    addListener: (event: 'updateStatus' | 'engineJob', listener: (payload: unknown) => void) => Promise<PluginListenerHandle>;
};

const native = registerPlugin<TNativeShell>('EvbShell');

async function invoke<TName extends keyof TMethods>(
    name: TName,
    input: v.InferInput<TMethods[TName]['input']>,
): Promise<v.InferOutput<TMethods[TName]['output']>> {
    const schema = ANDROID_BRIDGE_METHODS[name];
    const result = await native[name](v.parse(schema.input, input));
    // Capacitor resolves no-data PluginCall.resolve() with undefined.
    return v.parse<TMethods[TName]['output']>(schema.output, result === undefined ? {} : result);
}

export const evbShell = {
    pickDocuments: (input: v.InferInput<TMethods['pickDocuments']['input']>) => invoke('pickDocuments', input),
    takeDocumentIntent: (input: v.InferInput<TMethods['takeDocumentIntent']['input']>) => invoke('takeDocumentIntent', input),
    takeDocumentNotice: () => invoke('takeDocumentNotice', {}),
    beginDocument: (input: v.InferInput<TMethods['beginDocument']['input']>) => invoke('beginDocument', input),
    finishDocument: (input: v.InferInput<TMethods['finishDocument']['input']>) => invoke('finishDocument', input),
    statDocument: (input: v.InferInput<TMethods['statDocument']['input']>) => invoke('statDocument', input),
    async markBundleHealthy() {
        await invoke('markBundleHealthy', {});
    },
    async openExternal(input: { url: string }) {
        await invoke('openExternal', input);
    },
    submitEngine: (input: v.InferInput<TMethods['submitEngine']['input']>) => invoke('submitEngine', input),
    engineStatus: () => invoke('engineStatus', {}),
    resumeEngine: (id: string) => invoke('resumeEngine', { id }),
    cancelEngine: (id: string) => invoke('cancelEngine', { id }),
    acknowledgeEngine: (id: string) => invoke('acknowledgeEngine', { id }),
    promptEngine: (reason: v.InferInput<TMethods['promptEngine']['input']>['reason']) => invoke('promptEngine', { reason }),
    onEngineJob(listener: (event: v.InferOutput<typeof engineJobEvent>) => void) {
        return native.addListener('engineJob', (event) => listener(v.parse(engineJobEvent, event)));
    },
    getUpdateChannel: () => invoke('getUpdateChannel', {}),
    setUpdateChannel: (input: v.InferInput<TMethods['setUpdateChannel']['input']>) => invoke('setUpdateChannel', input),
    getUpdateState: () => invoke('getUpdateState', {}),
    checkUpdate: () => invoke('checkUpdate', {}),
    downloadUpdate: () => invoke('downloadUpdate', {}),
    installUpdate: (input: v.InferInput<TMethods['installUpdate']['input']>) => invoke('installUpdate', input),
    async deferUpdate() {
        await invoke('deferUpdate', {});
    },
    async skipUpdateVersion(input: { version: string }) {
        await invoke('skipUpdateVersion', input);
    },
    addListener(event: 'updateStatus', listener: (status: IAppUpdateStatus) => void) {
        return native.addListener(event, (status) => listener(v.parse(androidAppUpdateStatusSchema, status)));
    },
} satisfies Record<keyof TMethods | 'addListener' | 'onEngineJob', unknown>;
