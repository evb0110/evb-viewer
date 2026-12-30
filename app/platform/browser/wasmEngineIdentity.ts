import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import { SerializableError } from '@contracts/serializableError';

export type TObserveWasmIdentity = (digest: Promise<string> | undefined) => Promise<void>;

export class BrowserWasmIdentityError extends SerializableError<INativeErrorEnvelope> {
    constructor(message = 'The browser worker did not identify its WebAssembly module') {
        super({ code: 'native-failure', message });
    }
}
