import type { JobBroker } from '@electron/resources/jobBroker';

export function countWorkingJobLeases({ active, parked }: ReturnType<JobBroker['getSnapshot']>) {
    // With no jobs holding an attachment, each parked token is a separate memory-only charge.
    return parked.attachedBytes === 0 ? active - parked.tokens : active;
}
