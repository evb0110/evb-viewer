import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import { runDesktopQpdfWasm, type IRunDesktopQpdfWasmOptions } from '@electron/native-tools/qpdfWasmWorkerClient';
import type { IProcessResult } from '@electron/native-tools/processResult';

/** Runs a named qpdf command on the qpdf WebAssembly binary at `validationBinary`. */
export type TRunQpdfValidationCommand = (
    validationBinary: string,
    command: TQpdfCommand,
    options?: IRunDesktopQpdfWasmOptions,
) => Promise<IProcessResult>;

const runQpdfValidationCommand: TRunQpdfValidationCommand = (validationBinary, command, options = {}) =>
    runDesktopQpdfWasm(command, { ...options, wasmPath: validationBinary });

function parseObjectReference(ref: string) {
    const match = /^(\d+) (\d+) R$/u.exec(ref);
    if (!match) {
        throw new Error(`Invalid changed PDF object reference: ${ref}`);
    }
    return { objectNumber: match[1]!, generation: match[2]! };
}

export async function validateTargetedPdfObjects(
    pdfPath: string,
    validationBinary: string,
    changedObjectRefs: readonly string[],
    run: TRunQpdfValidationCommand = runQpdfValidationCommand,
) {
    for (const ref of changedObjectRefs) {
        const result = await run(
            validationBinary,
            { command: 'inspect', inspect: { kind: 'object', inputPath: pdfPath, ...parseObjectReference(ref) } },
            {
                timeoutMs: 60_000,
                maxStdoutBytes: 1024 * 1024,
                maxStderrBytes: 256 * 1024,
            },
        );
        const output = result.stdout.trim();
        if (!output || output === 'null') {
            throw new Error(`Changed PDF object ${ref} is missing from the staged output xref`);
        }
    }
}
