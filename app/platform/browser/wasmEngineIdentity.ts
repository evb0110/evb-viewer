import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import { isWasmSha256 } from '@contracts/precompiledWasmModule';
import { isRecord } from '@contracts/runtimeGuards';
import { SerializableError } from '@contracts/serializableError';

export type TObserveWasmIdentity = (digest: Promise<string> | undefined) => Promise<void>;

export class BrowserWasmIdentityError extends SerializableError<INativeErrorEnvelope> {
    constructor(message = 'The browser worker did not identify its WebAssembly module') {
        super({ code: 'native-failure', message });
    }
}

export function resultRequiresWasmIdentity(data: unknown) {
    return !isRecord(data) || (data.status !== 'failed' && data.status !== 'unavailable' && data.status !== 'storage-full');
}

export function createWasmIdentityObserver(required: boolean) {
    let sha256: string | undefined;
    const observe: TObserveWasmIdentity | undefined = required
        ? async (digest) => {
              let observed: string | undefined;
              try {
                  observed = await digest;
              } catch (error) {
                  throw new BrowserWasmIdentityError(`The browser could not identify its WebAssembly module: ${String(error)}`);
              }
              if (!isWasmSha256(observed)) {
                  throw new BrowserWasmIdentityError();
              }
              if (sha256 !== undefined && sha256 !== observed) {
                  throw new BrowserWasmIdentityError('The browser used different WebAssembly modules during the request');
              }
              sha256 = observed;
          }
        : undefined;
    return {
        observe,
        finish(data: unknown) {
            if (required && sha256 === undefined && resultRequiresWasmIdentity(data)) {
                throw new BrowserWasmIdentityError();
            }
            return sha256;
        },
    };
}
