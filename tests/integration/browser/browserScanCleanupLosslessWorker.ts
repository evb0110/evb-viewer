// fallow-ignore-file unused-file -- bundled by browserScanCleanupLosslessAcceptance.test.ts.

import '@app/platform/browser-api/browserPageOps.worker';

const channel = new BroadcastChannel('scan-cleanup-test-sink');
Blob.prototype.arrayBuffer = function () {
    channel.postMessage({ wholeWorkerRead: this.size });
    return Promise.reject(new Error('The page-ops worker must read PDF Blobs by range'));
};

const fault = new URL(self.location.href).searchParams.get('fault');
if (fault === 'quota' || fault === 'cancel') {
    const open = FileSystemFileHandle.prototype.createSyncAccessHandle;
    FileSystemFileHandle.prototype.createSyncAccessHandle = async function () {
        const handle = await open.call(this);
        if (fault === 'cancel') {
            // Leave the real exclusive lock held until the app terminates this worker.
            channel.postMessage({ locked: this.name });
            await new Promise<never>(() => undefined);
        }
        const write = handle.write.bind(handle);
        handle.write = (bytes, options) => {
            channel.postMessage({ attemptedWrite: bytes.byteLength });
            if ((options?.at ?? 0) + bytes.byteLength > 64) {
                throw new DOMException('Synthetic OPFS quota exhausted', 'QuotaExceededError');
            }
            return write(bytes, options);
        };
        return handle;
    };
}
