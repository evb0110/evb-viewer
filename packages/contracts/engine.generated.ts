// Generated from evb-engine by the generated_typescript test.

export type Event = { "type": "progress", completed: number, total: number, } | { "type": "result", result: JobResult, } | { "type": "error", code: string, message: string, };

export type ImageOptions = { names: Array<string>, imagePageWidthPoints?: number, };

export type ImageReport = { pageCount: number, };

export type Job = { "kind": "images-to-pdf", "options": ImageOptions };

export type JobResult = { output: string | null, } & ({ "kind": "images-to-pdf", "report": ImageReport });

export type Request = { inputs: Array<string>, scratch: string, job: Job, cores?: number, memoryMb?: number, };
