// Generated from evb-engine by the generated_typescript test.

export type Event = { "type": "progress", completed: number, total: number, } | { "type": "result", result: JobResult, } | { "type": "error", code: string, message: string, };

export type ImageOptions = { names: Array<string>, imagePageWidthPoints?: number, };

export type ImageReport = { pageCount: number, };

export type Job = { "kind": "pdf-structure", "options": StructureOperation } | { "kind": "images-to-pdf", "options": ImageOptions };

export type JobResult = { output: string | null, } & ({ "kind": "pdf-structure", "report": StructureReport } | { "kind": "images-to-pdf", "report": ImageReport });

export type Request = { inputs: Array<string>, scratch: string, job: Job, cores?: number, memoryMb?: number, };

export type StructureOperation = { "kind": "check" } | { "kind": "page-count" } | { "kind": "rewrite" } | { "kind": "conformance-repair" } | { "kind": "lossless-rewrite" } | { "kind": "optimize-rewrite", recompress: boolean, } | { "kind": "assemble-pages", primary: number | null, selections: Array<StructureSelection>, coalesce: boolean, } | { "kind": "rotate", rotations: Array<StructureRotation>, } | { "kind": "inspect", objects: Array<string>, };

export type StructureReport = { pageCount: number, warnings: Array<string>, };

export type StructureRotation = { degrees: number, range: string, };

export type StructureSelection = { input: number, range: string | null, };
