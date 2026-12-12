// fallow-ignore-file duplicate-export
// The dynamic module shape keeps this facade coupled to the runtime exports
// without creating the static import that this boundary exists to avoid.
type TAgentAssistantRuntimeModule = typeof import('@electron/features/agent/assistantService');

let runtimeModulePromise: Promise<TAgentAssistantRuntimeModule> | null = null;
let runtimeModule: TAgentAssistantRuntimeModule | null = null;

function loadAgentAssistantRuntime() {
    runtimeModulePromise ??= import('@electron/features/agent/assistantService').then((loadedRuntime) => {
        runtimeModule = loadedRuntime;
        return loadedRuntime;
    });
    return runtimeModulePromise;
}

export async function getAgentAssistantState(
    ...args: Parameters<TAgentAssistantRuntimeModule['getAgentAssistantState']>
): Promise<Awaited<ReturnType<TAgentAssistantRuntimeModule['getAgentAssistantState']>>> {
    const runtime = await loadAgentAssistantRuntime();
    return runtime.getAgentAssistantState(...args);
}

export async function sendAgentAssistantMessage(
    ...args: Parameters<TAgentAssistantRuntimeModule['sendAgentAssistantMessage']>
): Promise<Awaited<ReturnType<TAgentAssistantRuntimeModule['sendAgentAssistantMessage']>>> {
    const runtime = await loadAgentAssistantRuntime();
    return runtime.sendAgentAssistantMessage(...args);
}

export async function interruptAgentAssistant(
    ...args: Parameters<TAgentAssistantRuntimeModule['interruptAgentAssistant']>
): Promise<Awaited<ReturnType<TAgentAssistantRuntimeModule['interruptAgentAssistant']>>> {
    const runtime = await loadAgentAssistantRuntime();
    return runtime.interruptAgentAssistant(...args);
}

export async function resetAgentAssistantChat(
    ...args: Parameters<TAgentAssistantRuntimeModule['resetAgentAssistantChat']>
): Promise<Awaited<ReturnType<TAgentAssistantRuntimeModule['resetAgentAssistantChat']>>> {
    const runtime = await loadAgentAssistantRuntime();
    return runtime.resetAgentAssistantChat(...args);
}

export async function disposeAgentAssistantTabIfLoaded(
    ...args: Parameters<TAgentAssistantRuntimeModule['disposeAgentAssistantTab']>
): Promise<Awaited<ReturnType<TAgentAssistantRuntimeModule['disposeAgentAssistantTab']>>> {
    if (runtimeModule) {
        return runtimeModule.disposeAgentAssistantTab(...args);
    }
    if (!runtimeModulePromise) {
        return { ok: true };
    }
    const runtime = await runtimeModulePromise;
    return runtime.disposeAgentAssistantTab(...args);
}

export async function shutdownAgentAssistantIfLoaded() {
    if (runtimeModule) {
        // Calling the runtime before the first await synchronously invalidates
        // in-flight startup/send generations as soon as opt-out is observed.
        await runtimeModule.shutdownAgentAssistant();
        return;
    }
    if (!runtimeModulePromise) {
        return;
    }
    const runtime = await runtimeModulePromise;
    await runtime.shutdownAgentAssistant();
}

export async function preserveAssistantStateForShutdownIfLoaded() {
    if (runtimeModule) {
        await runtimeModule.preserveAssistantStateForShutdown();
        return;
    }
    if (!runtimeModulePromise) {
        return;
    }
    const runtime = await runtimeModulePromise;
    await runtime.preserveAssistantStateForShutdown();
}
