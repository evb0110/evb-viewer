import { spawn } from 'node:child_process';
import {
    existsSync,
    lstatSync,
    mkdirSync,
    mkdtempSync,
    readFileSync,
    renameSync,
    rmSync,
    symlinkSync,
    utimesSync,
    writeFileSync,
} from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => {
    const paths: Record<string, string> = { userData: '/profiles/default' };
    return { paths };
});

vi.mock('electron', () => ({ app: { getPath: (name: string) => mocks.paths[name] } }));

const { cleanupStaleAppTempNamespaces } = await import('@electron/utils/cleanupStaleAppTempNamespaces');
const { createAppTempNamespace, getAppTempDir, getAppTempDirPath, getAppTempDirPathForUserData, initializeAppTempNamespace } =
    await import('@electron/utils/appTempDir');
const { createManagedScratchTempDir, recordManagedScratchBackup, recordManagedScratchPublish, usingEngineCheckpoint } =
    await import('@electron/utils/managedScratchTemp');
const { readFileIdentity } = await import('@electron/utils/fileIdentity');
const { getOwnStartTime } = await import('@electron/utils/processIdentity');

describe('app temp directory namespace', () => {
    afterEach(() => {
        delete process.env.EVB_APP_TEMP_NAMESPACE;
        vi.unstubAllEnvs();
    });

    it.runIf(process.platform !== 'win32')('replaces an owner-marker symlink without writing through to its target', async () => {
        const previousUserDataPath = mocks.paths.userData ?? '/profiles/default';
        const previousNamespace = process.env.EVB_APP_TEMP_NAMESPACE;
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-app-temp-marker-'));
        const userDataPath = join(tempRoot, 'profile');
        const namespacePath = getAppTempDirPathForUserData(userDataPath, tempRoot);
        const markerPath = join(namespacePath, '.evb-app-temp-owner.json');
        const markerTarget = join(tempRoot, 'marker-target');

        try {
            vi.stubEnv('EVB_APP_STATE_DIR', tempRoot);
            mocks.paths.userData = userDataPath;
            initializeAppTempNamespace(userDataPath);
            mkdirSync(namespacePath, { recursive: true });
            writeFileSync(markerTarget, 'do not overwrite\n');
            symlinkSync(markerTarget, markerPath);

            getAppTempDir();
            // The owner is written once this process's start time is read.
            await getOwnStartTime();

            expect(readFileSync(markerTarget, 'utf8')).toBe('do not overwrite\n');
            expect(lstatSync(markerPath).isSymbolicLink()).toBe(false);
        } finally {
            if (previousNamespace === undefined) {
                delete process.env.EVB_APP_TEMP_NAMESPACE;
            } else {
                process.env.EVB_APP_TEMP_NAMESPACE = previousNamespace;
            }
            mocks.paths.userData = previousUserDataPath;
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('removes only old namespaces with valid dead owners and keeps legacy data', async () => {
        const previousUserDataPath = mocks.paths.userData ?? '/profiles/default';
        const previousNamespace = process.env.EVB_APP_TEMP_NAMESPACE;
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-app-temp-cleanup-'));
        const staleDate = new Date(Date.now() - 48 * 60 * 60 * 1000);
        const deadPath = getAppTempDirPathForUserData('/profiles/dead', tempRoot);
        const activePath = getAppTempDirPathForUserData('/profiles/active', tempRoot);
        const malformedPath = getAppTempDirPathForUserData('/profiles/malformed', tempRoot);
        const freshPath = getAppTempDirPathForUserData('/profiles/fresh', tempRoot);
        const recoveryUserDataPath = join(tempRoot, 'profile-with-checkpoint');
        const recoveryPath = getAppTempDirPathForUserData(recoveryUserDataPath, tempRoot);
        const legacyUserDataPath = join(tempRoot, 'legacy-profile');
        const legacyPath = getAppTempDirPathForUserData(legacyUserDataPath, tempRoot);
        const legacyOwner = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000);', '--', `--user-data-dir=${legacyUserDataPath}`], {
            stdio: 'ignore',
        });
        const deadOwner = spawn(process.execPath, ['-e', 'process.exit(0);'], { stdio: 'ignore' });
        const deadOwnerPid = deadOwner.pid;

        try {
            expect(legacyOwner.pid).toBeGreaterThan(0);
            if (!deadOwnerPid) {
                throw new Error('dead owner process did not provide a PID');
            }
            await new Promise<void>((resolve, reject) => {
                deadOwner.once('error', reject);
                deadOwner.once('exit', () => resolve());
            });
            vi.stubEnv('EVB_APP_STATE_DIR', join(tempRoot, 'state'));
            vi.stubEnv('TMPDIR', tempRoot);
            vi.stubEnv('TEMP', tempRoot);
            vi.stubEnv('TMP', tempRoot);
            mocks.paths.userData = '/profiles/current';
            initializeAppTempNamespace('/profiles/current');
            getAppTempDir();
            // The owner is written once this process's start time is read.
            const ownStartTime = await getOwnStartTime();
            expect(JSON.parse(readFileSync(join(getAppTempDirPath(), '.evb-app-temp-owner.json'), 'utf8'))).toMatchObject({
                namespace: createAppTempNamespace('/profiles/current'),
                userDataPath: '/profiles/current',
                pid: process.pid,
                startTime: ownStartTime,
            });

            mkdirSync(deadPath, { recursive: true });
            mkdirSync(activePath, { recursive: true });
            mkdirSync(join(legacyPath, 'pdf-work-live'), { recursive: true });
            mkdirSync(malformedPath, { recursive: true });
            mkdirSync(freshPath, { recursive: true });
            mkdirSync(recoveryPath, { recursive: true });
            mkdirSync(recoveryUserDataPath, { recursive: true });
            writeFileSync(
                join(deadPath, '.evb-app-temp-owner.json'),
                `${JSON.stringify({
                    namespace: createAppTempNamespace('/profiles/dead'),
                    userDataPath: '/profiles/dead',
                    pid: deadOwnerPid,
                    startedAt: 0,
                })}\n`,
            );
            writeFileSync(
                join(activePath, '.evb-app-temp-owner.json'),
                `${JSON.stringify({
                    namespace: createAppTempNamespace('/profiles/active'),
                    userDataPath: '/profiles/active',
                    pid: process.pid,
                    // A live owner: this process, with its creation time.
                    startTime: ownStartTime,
                    startedAt: Date.now(),
                })}\n`,
            );
            writeFileSync(
                join(recoveryPath, '.evb-app-temp-owner.json'),
                `${JSON.stringify({
                    namespace: createAppTempNamespace(recoveryUserDataPath),
                    userDataPath: recoveryUserDataPath,
                    pid: 4_194_306,
                    startedAt: 0,
                })}\n`,
            );
            writeFileSync(join(recoveryUserDataPath, 'workspace-checkpoint.json'), '{"checkpoint":true}\n');
            const recoveryCopies = ['readable', 'unreadable'].map((name) => {
                const profile = join(tempRoot, name);
                const namespacePath = getAppTempDirPathForUserData(profile, tempRoot);
                const workingCopy = join(namespacePath, 'pdf-work-dirty', 'document.pdf');
                mkdirSync(join(namespacePath, 'pdf-work-dirty'), { recursive: true });
                mkdirSync(profile, { recursive: true });
                writeFileSync(workingCopy, 'accepted unsaved bytes');
                writeFileSync(join(profile, 'original.pdf'), 'last saved bytes');
                const records = join(profile, 'workspace-recovery');
                if (name === 'readable') {
                    mkdirSync(records);
                    writeFileSync(
                        join(records, 'dirty.json'),
                        JSON.stringify({
                            workingCopyRef: workingCopy,
                            isDirty: true,
                        }),
                    );
                } else {
                    // ENOTDIR is a real read failure on every host, unlike a missing directory.
                    writeFileSync(records, 'unavailable recovery directory');
                }
                writeFileSync(
                    join(namespacePath, '.evb-app-temp-owner.json'),
                    JSON.stringify({
                        namespace: createAppTempNamespace(profile),
                        userDataPath: profile,
                        pid: deadOwnerPid,
                        startedAt: 0,
                    }),
                );
                utimesSync(namespacePath, staleDate, staleDate);
                return {
                    profile,
                    workingCopy,
                };
            });
            writeFileSync(join(legacyPath, 'pdf-work-live', 'recent.pdf'), 'still in use');
            writeFileSync(join(malformedPath, '.evb-app-temp-owner.json'), '{"namespace":"broken","pid":"unknown"}\n');
            utimesSync(deadPath, staleDate, staleDate);
            utimesSync(activePath, staleDate, staleDate);
            utimesSync(legacyPath, staleDate, staleDate);
            utimesSync(malformedPath, staleDate, staleDate);
            utimesSync(recoveryPath, staleDate, staleDate);
            const recentNestedFile = join(legacyPath, 'pdf-work-live', 'recent.pdf');
            const recentDate = new Date();
            utimesSync(recentNestedFile, recentDate, recentDate);

            const removed = await cleanupStaleAppTempNamespaces({ maxAgeMs: 60_000 });

            for (const { profile, workingCopy } of recoveryCopies) {
                expect(existsSync(workingCopy), 'recovery-directory inspection cannot discard unsaved bytes').toBe(true);
                expect(readFileSync(workingCopy, 'utf8')).toBe('accepted unsaved bytes');
                expect(readFileSync(join(profile, 'original.pdf'), 'utf8')).toBe('last saved bytes');
            }
            expect(removed).toBe(1);

            expect(existsSync(deadPath)).toBe(false);
            expect(existsSync(activePath)).toBe(true);
            expect(existsSync(legacyPath)).toBe(true);
            expect(existsSync(recentNestedFile)).toBe(true);
            expect(existsSync(malformedPath)).toBe(true);
            expect(existsSync(freshPath)).toBe(true);
            expect(existsSync(recoveryPath), 'checkpointed recovery namespace is retained').toBe(true);
            expect(existsSync(join(recoveryUserDataPath, 'workspace-checkpoint.json'))).toBe(true);
            expect(legacyOwner.exitCode).toBeNull();
            expect(existsSync(getAppTempDirPath())).toBe(true);
        } finally {
            if (legacyOwner.exitCode === null) {
                await new Promise<void>((resolve) => {
                    legacyOwner.once('exit', () => resolve());
                    legacyOwner.kill('SIGKILL');
                });
            }
            if (deadOwner.exitCode === null) {
                deadOwner.kill('SIGKILL');
            }
            if (previousNamespace === undefined) {
                delete process.env.EVB_APP_TEMP_NAMESPACE;
            } else {
                process.env.EVB_APP_TEMP_NAMESPACE = previousNamespace;
            }
            mocks.paths.userData = previousUserDataPath;
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });
    it('keeps a dead namespace whose document store holds documents', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-app-temp-journal-'));
        const staleDate = new Date(Date.now() - 48 * 60 * 60 * 1000);
        const deadOwner = spawn(process.execPath, ['-e', 'process.exit(0);'], { stdio: 'ignore' });
        try {
            await new Promise<void>((resolve) => deadOwner.once('exit', () => resolve()));
            vi.stubEnv('EVB_APP_STATE_DIR', join(tempRoot, 'state'));
            vi.stubEnv('TMPDIR', tempRoot);
            vi.stubEnv('TEMP', tempRoot);
            vi.stubEnv('TMP', tempRoot);
            mocks.paths.userData = '/profiles/current';
            initializeAppTempNamespace('/profiles/current');
            const deadNamespace = (profile: string, documents: boolean) => {
                const namespacePath = getAppTempDirPathForUserData(profile, tempRoot);
                mkdirSync(join(namespacePath, 'scratch'), { recursive: true });
                if (documents) {
                    // Unsaved work of that profile: only its own next start may collect it.
                    mkdirSync(join(namespacePath, 'document-store', 'documents', 'held'), { recursive: true });
                    writeFileSync(join(namespacePath, 'document-store', 'documents', 'held', 'manifest.json'), '{"version":1}\n');
                }
                writeFileSync(
                    join(namespacePath, '.evb-app-temp-owner.json'),
                    `${JSON.stringify({
                        namespace: createAppTempNamespace(profile),
                        userDataPath: profile,
                        pid: deadOwner.pid,
                        startedAt: 0,
                    })}\n`,
                );
                utimesSync(namespacePath, staleDate, staleDate);
                return namespacePath;
            };
            const journaled = deadNamespace('/profiles/with-documents', true);
            const finished = deadNamespace('/profiles/finished', false);

            await expect(cleanupStaleAppTempNamespaces({ maxAgeMs: 60_000 })).resolves.toBe(1);

            expect(existsSync(join(journaled, 'document-store', 'documents', 'held', 'manifest.json')), 'its own profile collects it').toBe(
                true,
            );
            expect(existsSync(finished)).toBe(false);
        } finally {
            mocks.paths.userData = '/profiles/default';
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it("puts back the original a dead namespace's export replaced before removing it, and keeps one it cannot or whose owner runs", async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-app-temp-export-'));
        const staleDate = new Date(Date.now() - 48 * 60 * 60 * 1000);
        const outDir = join(tempRoot, 'out');
        const deadOwner = spawn(process.execPath, ['-e', 'process.exit(0);'], { stdio: 'ignore' });
        const unrelated = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000);'], { stdio: 'ignore' });
        const lock = createServer();
        // A socket path must fit sun_path (104 bytes on macOS), which a deep task temp root does not.
        const socketRoot = mkdtempSync(join(process.platform === 'win32' ? tmpdir() : '/tmp', 'evb-sock-'));
        try {
            await new Promise<void>((resolve) => deadOwner.once('exit', () => resolve()));
            vi.stubEnv('EVB_APP_STATE_DIR', join(tempRoot, 'state'));
            vi.stubEnv('TMPDIR', tempRoot);
            vi.stubEnv('TEMP', tempRoot);
            vi.stubEnv('TMP', tempRoot);
            mocks.paths.userData = '/profiles/current';
            initializeAppTempNamespace('/profiles/current');
            mkdirSync(outDir);
            const exportInto = async (profile: string, name: string, owner: Record<string, unknown> = { pid: deadOwner.pid }) => {
                const namespacePath = getAppTempDirPathForUserData(profile, tempRoot);
                const target = join(outDir, name);
                const backup = join(outDir, `.${name.length.toString(16).padStart(16, '0')}.tmp`);
                writeFileSync(target, 'original');
                const scratch = await createManagedScratchTempDir('pdfExport-', namespacePath);
                writeFileSync(
                    join(scratch, '.evb-managed-scratch.json'),
                    JSON.stringify({
                        createdAt: 0,
                        pid: deadOwner.pid,
                        prefix: 'pdfExport-',
                    }),
                );
                await recordManagedScratchBackup(scratch, backup, target, (await readFileIdentity(target))!);
                writeFileSync(backup, 'original');
                writeFileSync(join(outDir, 'staged'), 'exported');
                await recordManagedScratchPublish(scratch, target, (await readFileIdentity(join(outDir, 'staged')))!);
                renameSync(join(outDir, 'staged'), target);
                writeFileSync(
                    join(namespacePath, '.evb-app-temp-owner.json'),
                    `${JSON.stringify({
                        namespace: createAppTempNamespace(profile),
                        userDataPath: profile,
                        ...owner,
                        startedAt: 0,
                    })}\n`,
                );
                utimesSync(namespacePath, staleDate, staleDate);
                return {
                    namespacePath,
                    target,
                    backup,
                };
            };
            const settled = await exportInto('/profiles/settled', 'page 1.png');
            const unsettled = await exportInto('/profiles/unsettled', 'page 22.png');
            rmSync(unsettled.backup);
            // Its owner still runs; the clock puts its recorded start before the boot.
            const live = await exportInto('/profiles/live', 'page 333.png', {
                pid: process.pid,
                startTime: await getOwnStartTime(),
            });
            // An older version recorded no start time, and a live process now has
            // its pid: the profile's single-instance lock decides. A free one
            // ends the run; a held one (a listening SingletonSocket) keeps it.
            const olderEnded = await exportInto(join(tempRoot, 'older-ended'), 'page 4444.png', { pid: unrelated.pid });
            const heldProfile = join(tempRoot, 'older-held');
            const olderHeld = process.platform === 'win32' ? null : await exportInto(heldProfile, 'page 55555.png', { pid: unrelated.pid });
            if (olderHeld) {
                await new Promise<void>((resolve, reject) => lock.once('error', reject).listen(join(socketRoot, 'l'), resolve));
                mkdirSync(heldProfile, { recursive: true });
                symlinkSync(join(socketRoot, 'l'), join(heldProfile, 'SingletonSocket'));
            }

            await expect(cleanupStaleAppTempNamespaces({ maxAgeMs: 60_000 })).resolves.toBe(2);

            expect(readFileSync(settled.target, 'utf8')).toBe('original');
            expect(existsSync(settled.backup)).toBe(false);
            expect(existsSync(settled.namespacePath)).toBe(false);
            expect(readFileSync(unsettled.target, 'utf8')).toBe('exported');
            expect(existsSync(unsettled.namespacePath), 'its record still names a published file').toBe(true);
            expect(readFileSync(live.target, 'utf8')).toBe('exported');
            expect(existsSync(live.backup)).toBe(true);
            expect(readFileSync(olderEnded.target, 'utf8')).toBe('original');
            expect(existsSync(olderEnded.namespacePath)).toBe(false);
            if (olderHeld) {
                expect(readFileSync(olderHeld.target, 'utf8')).toBe('exported');
            }
        } finally {
            unrelated.kill('SIGKILL');
            lock.close();
            rmSync(socketRoot, {
                force: true,
                recursive: true,
            });
            mocks.paths.userData = '/profiles/default';
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('keeps a young checkpoint from an aged profile namespace when another profile starts up, then sweeps it once stale', async () => {
        const previousUserDataPath = mocks.paths.userData ?? '/profiles/default';
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-app-temp-checkpoint-'));
        const staleDate = new Date(Date.now() - 48 * 60 * 60 * 1000);
        const deadOwner = spawn(process.execPath, ['-e', 'process.exit(0);'], { stdio: 'ignore' });
        const key = 'a'.repeat(64);
        const profileA = join(tempRoot, 'profile-a');
        const profileB = join(tempRoot, 'profile-b');

        try {
            await new Promise<void>((resolve) => deadOwner.once('exit', () => resolve()));
            vi.stubEnv('EVB_APP_STATE_DIR', tempRoot);
            vi.stubEnv('TMPDIR', tempRoot);
            vi.stubEnv('TEMP', tempRoot);
            vi.stubEnv('TMP', tempRoot);

            const namespaceA = getAppTempDirPathForUserData(profileA, tempRoot);
            mkdirSync(join(namespaceA, 'engine-checkpoints'), { recursive: true });
            writeFileSync(
                join(namespaceA, '.evb-app-temp-owner.json'),
                `${JSON.stringify({
                    namespace: createAppTempNamespace(profileA),
                    userDataPath: profileA,
                    pid: deadOwner.pid,
                    startedAt: staleDate.getTime(),
                })}\n`,
            );
            utimesSync(namespaceA, staleDate, staleDate);

            // Profile A creates a young checkpoint inside its already-aged namespace and is interrupted.
            let slotA = '';
            await expect(
                usingEngineCheckpoint(namespaceA, key, async (scratch) => {
                    slotA = scratch;
                    writeFileSync(join(scratch, 'page-4'), 'page-4-checkpoint');
                    throw new Error('interrupted');
                }),
            ).rejects.toThrow('interrupted');

            const page4Path = join(slotA, 'page-4');
            expect(existsSync(page4Path)).toBe(true);

            // Profile B starts up sharing the same state directory with default age thresholds.
            mocks.paths.userData = profileB;
            initializeAppTempNamespace(profileB);
            getAppTempDir();
            await expect(cleanupStaleAppTempNamespaces()).resolves.toBe(0);
            expect(existsSync(namespaceA)).toBe(true);
            expect(existsSync(page4Path)).toBe(true);

            // Once both the checkpoint slot and namespace age past the threshold, cleanup still removes them.
            utimesSync(slotA, staleDate, staleDate);
            utimesSync(namespaceA, staleDate, staleDate);
            await expect(cleanupStaleAppTempNamespaces()).resolves.toBe(1);
            expect(existsSync(namespaceA)).toBe(false);
        } finally {
            mocks.paths.userData = previousUserDataPath;
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });
});
