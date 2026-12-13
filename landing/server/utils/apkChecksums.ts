const CHECKSUM_TIMEOUT_MS = 1_200;
const MAX_CACHED_TAGS = 32;
const RETRY_AFTER_MS = 5 * 60_000;

async function loadChecksums(url: string) {
    const checksums = new Map<string, string>();
    try {
        const response = await fetch(url, { signal: AbortSignal.timeout(CHECKSUM_TIMEOUT_MS) });
        if (response.ok) {
            for (const line of (await response.text()).split(/\r?\n/u)) {
                const match = /^([a-f0-9]{64}) {2}([^/\\]+\.apk)$/iu.exec(line);
                if (match?.[1] && match[2]) {
                    if (checksums.has(match[2])) {
                        // Ambiguous manifest. Keep the certificate, omit the file hashes.
                        return new Map<string, string>();
                    }
                    checksums.set(match[2], match[1].toLowerCase());
                }
            }
        }
    } catch {
        // A missing checksum must not prevent downloads or certificate verification.
    }
    return checksums;
}

export function createApkChecksumLoader() {
    const cache = new Map<string, { pending: ReturnType<typeof loadChecksums>; expires: number }>();
    return (key: string, url: string) => {
        const cached = cache.get(key);
        if (cached && cached.expires > Date.now()) {
            return cached.pending;
        }

        cache.delete(key);
        const oldest = cache.keys().next().value;
        if (cache.size >= MAX_CACHED_TAGS && oldest !== undefined) {
            cache.delete(oldest);
        }
        // Coalesce concurrent requests, including SSR and direct requests for the same tag.
        const entry = { pending: loadChecksums(url), expires: Infinity };
        cache.set(key, entry);
        void entry.pending.then((checksums) => {
            if (!checksums.size) {
                entry.expires = Date.now() + RETRY_AFTER_MS;
            }
        });
        return entry.pending;
    };
}
