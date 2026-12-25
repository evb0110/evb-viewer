// The released app behind the interface of an external adapter, with one deliberate fault. It proves that the harness
// notices: `RT_FAULT` names the fault, `none` is the honest app.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { readdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import * as v from 'valibot';
import { assertNever } from '@contracts/assertNever';
import {
    childResult,
    readerModeSchema,
    readerSchema,
    RESULT_PREFIX,
    writerSchema,
    type TReaderMode,
} from '@scripts/release/roundtrip/contract';
import { childSandbox } from '@scripts/release/roundtrip/sandbox';

const faultSchema = v.picklist([
    'none',
    'stores-nothing',
    'changes-manifest',
    'changes-another-file',
    'moves-annotation',
    'stores-typed-as-accepted',
    'reports-typed-as-accepted',
    'forgets-accepted',
    'cancel-keeps-editor',
    'cancel-accepts-typed',
    'writes-when-taking-back',
]);
export type TFault = v.InferOutput<typeof faultSchema>;

const fault = v.parse(faultSchema, process.env.RT_FAULT);
const [operation, , value] = process.argv.slice(2);
const sandbox = childSandbox();
const emit = (result: unknown) => process.stdout.write(`\n${RESULT_PREFIX}${JSON.stringify(result)}\n`);

function released(script: 'legacyReader.ts' | 'legacyWriter.ts', ...flags: string[]) {
    return spawn(process.execPath, [...process.execArgv, join(import.meta.dirname, script), ...flags], {
        stdio: ['ignore', 'pipe', 'inherit'],
    });
}

async function write(scenario: string) {
    const child = released('legacyWriter.ts', '--scenario', scenario);
    for await (const line of createInterface({ input: child.stdout })) {
        if (!line.startsWith(RESULT_PREFIX)) {
            continue;
        }
        const marker = childResult(line, writerSchema);
        // The writer stands still at the crash. It ends first, so that nobody writes once the parent has the marker.
        const closed = once(child, 'close');
        child.kill('SIGKILL');
        await closed;
        emit({ ...marker, writer: 'native' });
        setTimeout(() => process.exit(1), 35_000);
        return;
    }
    throw new Error('The writer ended without a marker');
}

const entitySchema = v.looseObject({
    identity: v.looseObject({ id: v.string() }),
    text: v.optional(v.string()),
    rect: v.optional(v.looseObject({ left: v.number() })),
});
const draftSchema = v.looseObject({
    annotationRecovery: v.looseObject({
        payload: v.looseObject({
            entities: v.array(entitySchema),
            drafts: v.array(v.looseObject({ annotationId: v.string(), text: v.string() })),
        }),
    }),
});
const json = async (path: string): Promise<unknown> => JSON.parse(await readFile(path, 'utf8'));

async function storedDocument() {
    const documents = join(sandbox.storeRoot, 'documents');
    const [id] = await readdir(documents);
    if (!id) {
        throw new Error('No document');
    }
    const manifestPath = join(documents, id, 'manifest.json');
    const manifest = v.parse(v.looseObject({ drafts: v.string() }), await json(manifestPath));
    return { manifestPath, manifest, draftPath: join(documents, id, manifest.drafts) };
}

type TPayload = v.InferOutput<typeof draftSchema>['annotationRecovery']['payload'];
async function changeDraft(change: (payload: TPayload) => void) {
    const { draftPath } = await storedDocument();
    const draft = v.parse(draftSchema, await json(draftPath));
    change(draft.annotationRecovery.payload);
    await writeFile(draftPath, JSON.stringify(draft));
}

const acceptTyped = (payload: TPayload) => {
    for (const { annotationId, text } of payload.drafts) {
        const entity = payload.entities.find(({ identity }) => identity.id === annotationId);
        if (entity) {
            entity.text = text;
        }
    }
    payload.drafts = [];
};

/** What the released app is asked to do instead. */
function pass(mode: TReaderMode): TReaderMode {
    if (fault === 'stores-nothing' && mode === 'claim') {
        return 'recover';
    }
    if ((fault === 'cancel-keeps-editor' || fault === 'cancel-accepts-typed') && mode === 'cancel') {
        return 'claim';
    }
    return mode;
}

async function read(mode: TReaderMode) {
    const child = released('legacyReader.ts', '--mode', pass(mode));
    const closed = once(child, 'close');
    let stdout = '';
    for await (const chunk of child.stdout.setEncoding('utf8')) {
        stdout += String(chunk);
    }
    await closed;
    const result = childResult(stdout, readerSchema);
    const work = result.documents[0]?.work;
    switch (fault) {
        case 'none':
        case 'stores-nothing':
        case 'cancel-keeps-editor':
            break;
        case 'changes-manifest':
            if (mode === 'claim') {
                const { manifestPath, manifest } = await storedDocument();
                await writeFile(manifestPath, JSON.stringify({ ...manifest, baseline: 'another' }));
            }
            break;
        case 'changes-another-file':
            if (mode === 'claim') {
                await writeFile(join(sandbox.external, 'another.txt'), 'another');
            }
            break;
        case 'moves-annotation':
            if (mode === 'claim') {
                await changeDraft(({ entities }) => {
                    for (const { rect } of entities) {
                        if (rect) {
                            rect.left += 0.01;
                        }
                    }
                });
            }
            break;
        case 'stores-typed-as-accepted':
            if (mode === 'claim') {
                await changeDraft(acceptTyped);
            }
            break;
        case 'cancel-accepts-typed':
            if (mode === 'cancel') {
                await changeDraft(acceptTyped);
            }
            break;
        case 'reports-typed-as-accepted':
            if (work) {
                work.editors = [];
            }
            break;
        case 'forgets-accepted':
            if (work) {
                work.editors = work.editors.map(({ annotationId }) => ({ annotationId, accepted: null }));
            }
            break;
        case 'writes-when-taking-back':
            if (mode === 'recover') {
                await writeFile(join(sandbox.external, 'another.txt'), 'another');
            }
            break;
        default:
            assertNever(fault);
    }
    emit({ ...result, reader: 'native', mode });
}

if (operation === 'write') {
    await write(v.parse(v.string(), value));
} else {
    await read(v.parse(readerModeSchema, value));
}
