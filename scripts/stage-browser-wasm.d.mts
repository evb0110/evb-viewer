interface IBrowserWasmMember {
    name: string;
    sourcePath: string;
    sha256: string;
    key: string;
}

interface IBrowserWasmCohort {
    id: string;
    hosted: boolean;
    mv3: boolean;
    mirror: boolean;
    android: boolean;
    members: IBrowserWasmMember[];
}

export const BROWSER_WASM_CONTENT_DIRECTORY: string;
export const BROWSER_WASM_IMMUTABLE_CACHE: string;
export function browserWasmCohorts(memberHash: (sourcePath: string) => string): IBrowserWasmCohort[];
export function readStagedBrowserWasmCohorts(root: string): IBrowserWasmCohort[];
export function assertBrowserWasmMap(root: string, cohorts?: IBrowserWasmCohort[]): IBrowserWasmCohort[];
export function stageBrowserWasmCohorts(root: string): void;
export function writeUnstagedBrowserWasmMap(root: string): void;
