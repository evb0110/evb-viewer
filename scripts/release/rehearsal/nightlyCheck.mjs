/** Start the signed Mac Nightly on a disposable hosted runner, open a PDF,
 * save a note and read it back without the app.
 * Dependency-free: check_mac runs without pnpm or node_modules. */
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream, existsSync } from 'node:fs';
import { mkdtemp, readdir, readFile, realpath, writeFile } from 'node:fs/promises';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { nativeInstallerNames, nativeTargets } from '../nativeArtifacts.ts';
import { waitUntil } from './installedReader.ts';

const exec = promisify(execFile);
const EXT_PATTERN = /^[A-Za-z0-9]{1,16}$/u;
const DRAFTS_FILE_PATTERN = /^drafts-[A-Za-z0-9-]{1,64}\.json$/u;

const isRecord = (/** @type {unknown} */ value) => typeof value === 'object' && value !== null && !Array.isArray(value);

/** Builds a minimal single-page PDF 1.4 without external libraries. @param {string} text */
export function createMinimalPdf(text) {
    const escaped = text.replaceAll('\\', '\\\\').replaceAll('(', '\\(').replaceAll(')', '\\)');
    const stream = `BT /F1 16 Tf 40 730 Td (${escaped}) Tj ET\n`;
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
        '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n',
        '4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
        `5 0 obj\n<< /Length ${Buffer.byteLength(stream, 'utf8')} >>\nstream\n${stream}endstream\nendobj\n`,
    ];
    let body = '%PDF-1.4\n';
    /** @type {number[]} */
    const offsets = [];
    for (const object of objects) {
        offsets.push(Buffer.byteLength(body, 'utf8'));
        body += object;
    }
    const xrefStart = Buffer.byteLength(body, 'utf8');
    body += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
    for (const offset of offsets) {
        body += `${String(offset).padStart(10, '0')} 00000 n \n`;
    }
    body += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefStart}\n%%EOF\n`;
    return Buffer.from(body, 'utf8');
}

/** @param {string} file */
async function fingerprint(file) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(file)) {
        hash.update(chunk);
    }
    return hash.digest('hex');
}

/** @param {unknown} raw */
function parseRecovery(raw) {
    if (!isRecord(raw) || !isRecord(raw.annotationRecovery)) {
        throw new Error('Unreadable annotation recovery record');
    }
    const recovery = raw.annotationRecovery;
    if (
        recovery.artifactId !== 'document-drafts' ||
        typeof recovery.workingByteRevision !== 'string' ||
        !isRecord(recovery.payload) ||
        recovery.payload.version !== 3 ||
        !Array.isArray(recovery.payload.drafts) ||
        !Array.isArray(recovery.payload.entities)
    ) {
        throw new Error('Unexpected annotation recovery payload');
    }
    const drafts = recovery.payload.drafts.map((item) => {
        if (
            !isRecord(item) ||
            typeof item.annotationId !== 'string' ||
            (item.kind !== 'text-box' && item.kind !== 'note') ||
            typeof item.text !== 'string'
        ) {
            throw new Error('Unexpected annotation draft entry');
        }
        return { annotationId: item.annotationId, kind: item.kind, text: item.text };
    });
    const entities = recovery.payload.entities.map((item) => {
        if (!isRecord(item) || !isRecord(item.identity) || typeof item.identity.id !== 'string') {
            throw new Error('Unexpected annotation entity entry');
        }
        if (item.kind === 'text-box' && typeof item.text === 'string') {
            return { id: item.identity.id, kind: /** @type {'text-box'} */ ('text-box'), text: item.text };
        }
        if (item.kind === 'note' && typeof item.contents === 'string') {
            return { id: item.identity.id, kind: /** @type {'note'} */ ('note'), text: item.contents };
        }
        throw new Error('Unexpected annotation entity kind');
    });
    return { revision: recovery.workingByteRevision, drafts, entities };
}

/**
 * Reads durable document-store manifest and drafts records matching `source`.
 * @param {string} profile
 * @param {string} source
 * @param {{ readonly draft: string } | { readonly annotation: string; readonly kind: 'text-box' | 'note'; readonly text: string }} expected
 */
export async function readCheckpoint(profile, source, expected) {
    const matches = [];
    const documents = join(profile, 'document-store', 'documents');
    for (const entry of await readdir(documents, { withFileTypes: true })) {
        if (!entry.isDirectory()) {
            continue;
        }
        const directory = join(documents, entry.name);
        const manifest = JSON.parse(await readFile(join(directory, 'manifest.json'), 'utf8'));
        if (
            !isRecord(manifest) ||
            manifest.version !== 1 ||
            typeof manifest.ext !== 'string' ||
            !EXT_PATTERN.test(manifest.ext) ||
            typeof manifest.next !== 'number' ||
            !Number.isSafeInteger(manifest.next) ||
            manifest.next < 0 ||
            !Array.isArray(manifest.history)
        ) {
            throw new Error('Unreadable document manifest');
        }
        if (manifest.destination !== source || manifest.drafts === undefined) {
            continue;
        }
        if (typeof manifest.drafts !== 'string' || !DRAFTS_FILE_PATTERN.test(manifest.drafts)) {
            throw new Error('Unreadable document manifest');
        }
        const bytes = await readFile(join(directory, manifest.drafts));
        const { revision, drafts, entities } = parseRecovery(JSON.parse(bytes.toString('utf8')));
        for (const entity of entities) {
            const annotation = entity.id;
            const editors = drafts.filter((draft) => draft.annotationId === annotation);
            assert.ok(editors.length <= 1, 'Duplicate open editor');
            const [editor] = editors;
            if (editor) {
                assert.equal(editor.kind, entity.kind, 'Draft and entity disagree about the annotation type');
            }
            const match =
                'draft' in expected
                    ? editor?.text === expected.draft
                    : !editor && entity.kind === expected.kind && annotation === expected.annotation && entity.text === expected.text;
            if (!match) {
                continue;
            }
            assert.equal(entities.filter((item) => item.id === annotation).length, 1);
            matches.push({
                directory,
                annotation,
                kind: entity.kind,
                revision,
                sha256: createHash('sha256').update(bytes).digest('hex'),
            });
        }
    }
    assert.ok(matches.length <= 1, 'The note was recovered more than once');
    return matches[0];
}

/**
 * @param {string} profile
 * @param {string} source
 * @param {{ readonly draft: string } | { readonly annotation: string; readonly kind: 'text-box' | 'note'; readonly text: string }} expected
 */
async function waitForCheckpoint(profile, source, expected) {
    const deadline = Date.now() + 20_000;
    do {
        try {
            const found = await readCheckpoint(profile, source, expected);
            if (found) {
                return found;
            }
        } catch (error) {
            // The manifest and the previous immutable drafts file can be
            // replaced between reads while the user is still typing.
            if (!(isRecord(error) && error.code === 'ENOENT')) {
                throw error;
            }
        }
        await delay(100);
    } while (Date.now() < deadline);
    throw new Error('The installed client did not checkpoint the ' + ('draft' in expected ? 'open editor' : 'committed note'));
}

/** @param {string} file @param {readonly string[]} args */
async function output(file, args) {
    return (await exec(file, args, { timeout: 180_000 })).stdout.trim();
}

async function main() {
    const env = process.env;
    assert.equal(env.RUNNER_ENVIRONMENT, 'github-hosted', 'Nightly check requires a GitHub-hosted runner');
    assert.equal(env.RUNNER_OS, 'macOS', 'Nightly check requires macOS');
    assert.equal(env.EVB_NIGHTLY_CHECK, 'true', 'Nightly check requires EVB_NIGHTLY_CHECK=true');
    const version = env.EVB_RELEASE_VERSION;
    assert.ok(typeof version === 'string' && version.length > 0, 'Nightly check requires EVB_RELEASE_VERSION');
    const team = env.EVB_MACOS_DEVELOPER_TEAM_ID;
    assert.ok(typeof team === 'string' && /^[A-Z0-9]{10}$/u.test(team), 'Nightly check requires EVB_MACOS_DEVELOPER_TEAM_ID');
    const packages = process.argv[2];
    assert.ok(typeof packages === 'string' && packages.length > 0, 'Nightly check requires the packages directory');

    const support = join(homedir(), 'Library/Application Support');
    const profile = join(support, 'EVB Viewer');
    // EVB Viewer keeps its drafts here, in one folder per profile. Next keeps them in its profile.
    const states = join(support, 'evb-viewer-state');
    const app = '/Applications/EVB Viewer.app';
    assert.ok(!existsSync(profile) && !existsSync(states) && !existsSync(app), 'The check needs a fresh account without EVB Viewer');

    const directory = await mkdtemp(join(tmpdir(), 'nightly-check-'));
    const { primary } = nativeInstallerNames(nativeTargets('mac')['mac-arm64'], version, 'native-nightly');
    const installer = join(resolve(packages), primary);
    const mount = join(directory, 'disk');
    await output('xcrun', ['stapler', 'validate', installer]);
    await output('hdiutil', ['attach', '-readonly', '-nobrowse', '-noautoopen', '-mountpoint', mount, installer]);
    try {
        await output('ditto', [join(mount, 'EVB Viewer.app'), app]);
    } finally {
        await output('hdiutil', ['detach', mount]);
    }
    await output('codesign', [
        '--verify',
        '--strict',
        '--deep',
        `-R=anchor apple generic and identifier "com.evb.viewer" and certificate leaf[subject.OU] = "${team}"`,
        app,
    ]);
    await output('spctl', ['--assess', '--type', 'execute', app]);
    const executable = join(app, 'Contents/MacOS/EVB Viewer');
    assert.equal(await output(executable, ['--version']), version);

    const input = join(directory, 'reader-input');
    await output('swiftc', ['scripts/release/rehearsal/installedWindow.swift', '-o', input]);
    const reader = {
        /** @param {...string} names */
        async keys(...names) {
            const pid = Number(await output(input, [executable, ...names]));
            assert.ok(Number.isSafeInteger(pid));
            assert.ok(names.length === 0 || pid > 0, 'EVB Viewer exited before input');
            return pid;
        },
        async stopped() {
            await waitUntil('EVB Viewer to quit', async () => (await reader.keys()) === 0);
        },
    };
    const savedNotes = async (/** @type {string} */ file) => JSON.parse(await output(input, ['pdf-notes', file]));

    const created = join(directory, 'nightly check.pdf');
    await writeFile(created, createMinimalPdf('Nightly check'), { flag: 'wx' });
    const source = await realpath(created);

    const child = spawn(executable, [source], { stdio: 'ignore' });
    child.on('error', (error) => console.error('EVB Viewer did not start:', error.message));
    child.unref();
    try {
        await waitUntil('EVB Viewer to start', async () => (await reader.keys()) > 0);
        await waitUntil('the PDF among the recent files', async () => existsSync(join(profile, 'recentFiles.json')));
        await reader.keys('note', 'place', '2');
        const [state, ...others] = await readdir(states);
        assert.ok(state && others.length === 0, 'Expected the drafts of one profile');
        const drafts = join(states, state);
        const note = await waitForCheckpoint(drafts, source, { draft: '2' });
        const expected = [{ annotation: note.annotation, kind: note.kind, text: '2' }];
        const before = await fingerprint(source);
        await reader.keys('commit');
        // The editor commits asynchronously. Retrying Save could cause a second
        // publication and conceal a missed first input.
        await waitForCheckpoint(drafts, source, expected[0]);
        await reader.keys('save');
        await waitUntil('publication', async () => (await fingerprint(source)) !== before);
        assert.deepEqual(await savedNotes(source), expected);
        await reader.keys('quit');
        await reader.stopped();
        assert.deepEqual(await savedNotes(source), expected);
        console.log('Independent PDF readback after save and exit', expected.length, 'notes');
        console.log('EVB Viewer', version, 'started, opened a PDF and saved a note');
    } catch (error) {
        await output('screencapture', ['-x', join(resolve(packages), 'failure.png')]).catch(() => {});
        throw error;
    }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    await main();
}
