import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    type IJobBrokerParkedMemory,
    type IJobBrokerRunContext,
    type JobBroker,
} from '@electron/resources/jobBroker';

export const DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES = 64 * 1024 * 1024;

export function resolveDesktopWasmLaneBroker(context: IJobBrokerRunContext | undefined) {
    const configured = getConfiguredMainJobBroker();
    return context !== undefined && getActiveJobBrokerLease(context, configured ?? undefined) !== undefined ? context.broker : configured;
}

let nextLaneId = 0;

/** Owns one worker thread's retained allocation until its exit is proven. */
export class DesktopWasmLaneMemory {
    private readonly id = `desktop-wasm-${++nextLaneId}`;
    private parked: IJobBrokerParkedMemory | undefined;
    public bytes = 0;

    public constructor(public readonly broker: JobBroker | null) {}

    public get token() {
        return this.parked?.live ? this.parked : undefined;
    }

    public attach(context: IJobBrokerRunContext, budget: number, bytes: number) {
        this.parked = context.broker.attachLaneMemory(context.lease, {
            laneId: this.id,
            coveredBudgetBytes: budget,
            bytes,
            ...(this.token === undefined ? {} : {parked: this.token}),
        });
        return this.parked.overBudget;
    }

    public stage(context: IJobBrokerRunContext, budget: number, enclosed: boolean, bytes: number) {
        this.bytes = bytes;
        if (enclosed) {
            return this.attach(context, budget, bytes);
        }
        this.parked = context.broker.stageParkedMemory(context.lease, bytes);
        return false;
    }

    public release() {
        this.parked?.release();
        this.parked = undefined;
    }
}
