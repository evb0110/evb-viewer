import { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';
import * as fs from 'node:fs';
import { closeSync, ftruncateSync, linkSync, openSync, readFileSync, symlinkSync, writeFileSync, writeSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { RESPONSE_WRITTEN, WRITTEN_HEADER } from '@contracts/browserPageOpsWasm.generated';
import { WASM_REQUEST_ALLOCATION_ABI_VERSION } from '@contracts/getCheckedWasmMemoryView';
import { createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest, type IHostIoContext } from '@node-runtime/pdfPageOpsWasmRunner';

vi.mock('node:fs', { spy: true });

/**
 * Minimal hand-assembled WebAssembly module that implements the EVB allocation
 * ABI and dispatches one host-I/O test command per `runFileRequest`:
 *
 * Request binary layout (little-endian):
 *   u32 op:
 *     1 = source_read(sourceIndex, offset, len) -> output = read bytes
 *     2 = sink_write(at, payloadBytes) -> output = [0]
 *     3 = source_copy(sourceIndex, offset, len, at) -> output = [0]
 *     4 = sink_read(offset, len) -> output = read bytes
 *     5 = source_len(sourceIndex) -> output = f64 length (8 bytes LE)
 *     6 = source_read -> sink_write -> source_read (same command!)
 *     7 = source_read -> source_copy -> source_read (same command!)
 *     8 = source_read -> sink_write -> sink_read (same command!)
 *     9 = source_read -> sink_write -> source_len -> source_read (same command!)
 *
 * To keep the WASM bytecode tiny and auditable, it runs a sequence of fixed
 * 24-byte instructions in a loop:
 *   offset  0: i32 opcode (1=source_read, 2=sink_write, 3=source_copy, 4=sink_read, 5=source_len)
 *   offset  4: i32 arg0 (sourceIndex or writeOffset)
 *   offset  8: i32 arg1 (offset/at)
 *   offset 12: i32 arg2 (len)
 *   offset 16: i32 arg3 (at for source_copy, or payloadOffset in request for sink_write)
 *   offset 20: i32 flags (bit 0: expect failure (-1), do not abort)
 *
 * Output buffer starts at linear memory offset 32768 (0x8000):
 *   For each instruction, appends 4-byte i32 status followed by read bytes (if op 1/4 and status==0)
 *   or 8-byte f64 length (if op 5).
 */
function encodeUleb128(value: number): number[] {
    const out: number[] = [];
    let v = value >>> 0;
    do {
        let byte = v & 0x7f;
        v >>>= 7;
        if (v !== 0) {
            byte |= 0x80;
        }
        out.push(byte);
    } while (v !== 0);
    return out;
}

function encodeSleb128(value: number): number[] {
    const out: number[] = [];
    let v = value | 0;
    let more = true;
    while (more) {
        let byte = v & 0x7f;
        v >>= 7;
        if ((v === 0 && (byte & 0x40) === 0) || (v === -1 && (byte & 0x40) !== 0)) {
            more = false;
        } else {
            byte |= 0x80;
        }
        out.push(byte);
    }
    return out;
}

function encodeString(text: string): number[] {
    const bytes = [...new TextEncoder().encode(text)];
    return [...encodeUleb128(bytes.length), ...bytes];
}

function encodeSection(id: number, body: number[]): number[] {
    return [id, ...encodeUleb128(body.length), ...body];
}

function encodeVec(items: number[][]): number[] {
    return [...encodeUleb128(items.length), ...items.flat()];
}

const I32 = 0x7f;
const F64 = 0x7c;

function buildHostIoProbeWasmModule(): WebAssembly.Module {
    // Types:
    // 0: () -> i32
    // 1: (i32) -> i32
    // 2: (i32, i32) -> ()
    // 3: (i32, i32) -> i32
    // 4: (i32) -> f64                      [evb_host_source_len]
    // 5: (i32, f64, i32, i32) -> i32       [evb_host_source_read]
    // 6: (i32, f64, f64, f64) -> i32       [evb_host_source_copy]
    // 7: (f64, i32, i32) -> i32            [evb_host_sink_write / evb_host_sink_read]
    const types = [
        [0x60, 0, 1, I32],
        [0x60, 1, I32, 1, I32],
        [0x60, 2, I32, I32, 0],
        [0x60, 2, I32, I32, 1, I32],
        [0x60, 1, I32, 1, F64],
        [0x60, 4, I32, F64, I32, I32, 1, I32],
        [0x60, 4, I32, F64, F64, F64, 1, I32],
        [0x60, 3, F64, I32, I32, 1, I32],
    ];

    // Imports (func indices 0..4):
    // 0: evb_host.evb_host_source_len (type 4)
    // 1: evb_host.evb_host_source_read (type 5)
    // 2: evb_host.evb_host_source_copy (type 6)
    // 3: evb_host.evb_host_sink_write (type 7)
    // 4: evb_host.evb_host_sink_read (type 7)
    const imports = [
        [...encodeString('evb_host'), ...encodeString('evb_host_source_len'), 0x00, 4],
        [...encodeString('evb_host'), ...encodeString('evb_host_source_read'), 0x00, 5],
        [...encodeString('evb_host'), ...encodeString('evb_host_source_copy'), 0x00, 6],
        [...encodeString('evb_host'), ...encodeString('evb_host_sink_write'), 0x00, 7],
        [...encodeString('evb_host'), ...encodeString('evb_host_sink_read'), 0x00, 7],
    ];

    // Defined functions (indices 5..13):
    // 5: evb_wasm_request_allocation_abi_version (type 0)
    // 6: evb_pdf_page_ops_alloc (type 1)
    // 7: evb_pdf_page_ops_free (type 2)
    // 8: evb_pdf_page_ops_run (type 3)
    // 9: evb_pdf_page_ops_output_ptr (type 0)
    // 10: evb_pdf_page_ops_output_len (type 0)
    // 11: evb_pdf_page_ops_error_ptr (type 0)
    // 12: evb_pdf_page_ops_error_len (type 0)
    // 13: evb_pdf_page_ops_append_admission (type 3)
    const funcTypes = [0, 1, 2, 3, 0, 0, 0, 0, 3];

    // Memory: 2 pages (128 KiB).
    // Request buffer at 4096 (0x1000), output buffer at 32768 (0x8000).
    // Global 0 (mut i32): lastOutputLen
    const globals = [[I32, 0x01, 0x41, ...encodeSleb128(0), 0x0b]];

    const exportsList = [
        [...encodeString('memory'), 0x02, 0],
        [...encodeString('evb_wasm_request_allocation_abi_version'), 0x00, 5],
        [...encodeString('evb_pdf_page_ops_alloc'), 0x00, 6],
        [...encodeString('evb_pdf_page_ops_free'), 0x00, 7],
        [...encodeString('evb_pdf_page_ops_run'), 0x00, 8],
        [...encodeString('evb_pdf_page_ops_output_ptr'), 0x00, 9],
        [...encodeString('evb_pdf_page_ops_output_len'), 0x00, 10],
        [...encodeString('evb_pdf_page_ops_error_ptr'), 0x00, 11],
        [...encodeString('evb_pdf_page_ops_error_len'), 0x00, 12],
        [...encodeString('evb_pdf_page_ops_append_admission'), 0x00, 13],
    ];

    const encodeBody = (locals: Array<[number, number]>, code: number[]) => {
        const body = [...encodeVec(locals.map(([count, ty]) => [...encodeUleb128(count), ty])), ...code, 0x0b];
        return [...encodeUleb128(body.length), ...body];
    };

    const i32Const = (n: number) => [0x41, ...encodeSleb128(n)];
    const localGet = (idx: number) => [0x20, ...encodeUleb128(idx)];
    const localSet = (idx: number) => [0x21, ...encodeUleb128(idx)];
    const localTee = (idx: number) => [0x22, ...encodeUleb128(idx)];
    const globalGet = (idx: number) => [0x23, ...encodeUleb128(idx)];
    const globalSet = (idx: number) => [0x24, ...encodeUleb128(idx)];
    const i32Load = (offset: number) => [0x28, 0x02, ...encodeUleb128(offset)];
    const i32Store = (offset: number) => [0x36, 0x02, ...encodeUleb128(offset)];
    const f64Store = (offset: number) => [0x39, 0x03, ...encodeUleb128(offset)];
    const call = (idx: number) => [0x10, ...encodeUleb128(idx)];

    // Function 8: run(reqPtr: local 0, reqLen: local 1) -> i32
    // Request header:
    //   [0..4]: i32 count (number of 24-byte instructions starting at reqPtr + 4)
    //   [4 .. 4 + count * 24]: instructions
    //   [4 + count * 24 ..]: raw payload bytes referenced by arg3 (offset from reqPtr)
    // Locals:
    //   2: i (instruction index)
    //   3: count
    //   4: instPtr
    //   5: outCursor (absolute pointer in memory, starts at 32768)
    //   6: op
    //   7: status
    //   8: len
    const runCode: number[] = [
        // count = i32.load(reqPtr)
        ...localGet(0),
        ...i32Load(0),
        ...localSet(3),
        // i = 0
        ...i32Const(0),
        ...localSet(2),
        // outCursor = 32768
        ...i32Const(32768),
        ...localSet(5),
        // block $done
        0x02,
        0x40,
        // loop $loop
        0x03,
        0x40,
        // if i >= count: br $done
        ...localGet(2),
        ...localGet(3),
        0x4e, // i32.ge_s
        0x0d,
        1,
        // instPtr = reqPtr + 4 + i * 24
        ...localGet(0),
        ...i32Const(4),
        0x6a, // i32.add
        ...localGet(2),
        ...i32Const(24),
        0x6c, // i32.mul
        0x6a, // i32.add
        ...localSet(4),
        // op = load(instPtr + 0)
        ...localGet(4),
        ...i32Load(0),
        ...localSet(6),
        // len = load(instPtr + 12)
        ...localGet(4),
        ...i32Load(12),
        ...localSet(8),

        // if op == 1 (source_read):
        ...localGet(6),
        ...i32Const(1),
        0x46, // i32.eq
        0x04,
        0x40,
        // status = evb_host_source_read(arg0, f64(arg1), outCursor + 4, len)
        ...localGet(4),
        ...i32Load(4),
        ...localGet(4),
        ...i32Load(8),
        0xb8, // f64.convert_i32_u
        ...localGet(5),
        ...i32Const(4),
        0x6a,
        ...localGet(8),
        ...call(1),
        ...localSet(7),
        // store status at outCursor
        ...localGet(5),
        ...localGet(7),
        ...i32Store(0),
        // outCursor += 4 + (status == 0 ? len : 0)
        ...localGet(5),
        ...i32Const(4),
        0x6a,
        ...localSet(5),
        ...localGet(7),
        0x45, // i32.eqz
        0x04,
        0x40,
        ...localGet(5),
        ...localGet(8),
        0x6a,
        ...localSet(5),
        0x0b, // end if status == 0
        0x0b, // end if op == 1

        // if op == 2 (sink_write):
        ...localGet(6),
        ...i32Const(2),
        0x46,
        0x04,
        0x40,
        // status = evb_host_sink_write(f64(arg1), reqPtr + arg3, len)
        ...localGet(4),
        ...i32Load(8),
        0xb8,
        ...localGet(0),
        ...localGet(4),
        ...i32Load(16),
        0x6a,
        ...localGet(8),
        ...call(3),
        ...localSet(7),
        ...localGet(5),
        ...localGet(7),
        ...i32Store(0),
        ...localGet(5),
        ...i32Const(4),
        0x6a,
        ...localSet(5),
        0x0b,

        // if op == 3 (source_copy):
        ...localGet(6),
        ...i32Const(3),
        0x46,
        0x04,
        0x40,
        // status = evb_host_source_copy(arg0, f64(arg1), f64(len), f64(arg3))
        ...localGet(4),
        ...i32Load(4),
        ...localGet(4),
        ...i32Load(8),
        0xb8,
        ...localGet(8),
        0xb8,
        ...localGet(4),
        ...i32Load(16),
        0xb8,
        ...call(2),
        ...localSet(7),
        ...localGet(5),
        ...localGet(7),
        ...i32Store(0),
        ...localGet(5),
        ...i32Const(4),
        0x6a,
        ...localSet(5),
        0x0b,

        // if op == 4 (sink_read):
        ...localGet(6),
        ...i32Const(4),
        0x46,
        0x04,
        0x40,
        // status = evb_host_sink_read(f64(arg1), outCursor + 4, len)
        ...localGet(4),
        ...i32Load(8),
        0xb8,
        ...localGet(5),
        ...i32Const(4),
        0x6a,
        ...localGet(8),
        ...call(4),
        ...localSet(7),
        ...localGet(5),
        ...localGet(7),
        ...i32Store(0),
        ...localGet(5),
        ...i32Const(4),
        0x6a,
        ...localSet(5),
        ...localGet(7),
        0x45,
        0x04,
        0x40,
        ...localGet(5),
        ...localGet(8),
        0x6a,
        ...localSet(5),
        0x0b,
        0x0b,

        // if op == 5 (source_len):
        ...localGet(6),
        ...i32Const(5),
        0x46,
        0x04,
        0x40,
        // store status=0 at outCursor, store f64 len at outCursor + 4, advance 12
        ...localGet(5),
        ...i32Const(0),
        ...i32Store(0),
        ...localGet(5),
        ...localGet(4),
        ...i32Load(4),
        ...call(0),
        ...f64Store(4),
        ...localGet(5),
        ...i32Const(12),
        0x6a,
        ...localSet(5),
        0x0b,

        // i += 1; br $loop
        ...localGet(2),
        ...i32Const(1),
        0x6a,
        ...localSet(2),
        0x0c,
        0,
        0x0b, // end loop
        0x0b, // end block
        // lastOutputLen = outCursor - 32768
        ...localGet(5),
        ...i32Const(32768),
        0x6b, // i32.sub
        ...localTee(7),
        ...globalSet(0),
        ...i32Const(0),
    ];

    const bodies = [
        encodeBody([], i32Const(WASM_REQUEST_ALLOCATION_ABI_VERSION)),
        encodeBody([], i32Const(4096)),
        encodeBody([], []),
        encodeBody([[7, I32]], runCode),
        encodeBody([], i32Const(32768)),
        encodeBody([], globalGet(0)),
        encodeBody([], i32Const(0)),
        encodeBody([], i32Const(0)),
        encodeBody([], i32Const(0)),
    ];

    const bytes = [
        0x00,
        0x61,
        0x73,
        0x6d,
        0x01,
        0x00,
        0x00,
        0x00,
        ...encodeSection(1, encodeVec(types)),
        ...encodeSection(2, encodeVec(imports)),
        ...encodeSection(3, encodeVec(funcTypes.map((t) => [t]))),
        ...encodeSection(5, encodeVec([[0x00, 2]])),
        ...encodeSection(6, encodeVec(globals)),
        ...encodeSection(7, encodeVec(exportsList)),
        ...encodeSection(10, encodeVec(bodies)),
    ];
    return new WebAssembly.Module(new Uint8Array(bytes));
}

type TProbeInstruction =
    | { op: 'source_read'; sourceIndex: number; offset: number; len: number }
    | { op: 'sink_write'; at: number; bytes: Uint8Array }
    | { op: 'source_copy'; sourceIndex: number; offset: number; len: number; at: number }
    | { op: 'sink_read'; offset: number; len: number }
    | { op: 'source_len'; sourceIndex: number };

function encodeProbeScript(instructions: readonly TProbeInstruction[]): Uint8Array {
    const headerBytes = 4 + instructions.length * 24;
    let payloadBytes = 0;
    for (const inst of instructions) {
        if (inst.op === 'sink_write') {
            payloadBytes += inst.bytes.byteLength;
        }
    }
    const buf = new Uint8Array(headerBytes + payloadBytes);
    const view = new DataView(buf.buffer);
    view.setInt32(0, instructions.length, true);
    let payloadCursor = headerBytes;
    for (let i = 0; i < instructions.length; i += 1) {
        const base = 4 + i * 24;
        const inst = instructions[i]!;
        switch (inst.op) {
            case 'source_read':
                view.setInt32(base + 0, 1, true);
                view.setInt32(base + 4, inst.sourceIndex, true);
                view.setInt32(base + 8, inst.offset, true);
                view.setInt32(base + 12, inst.len, true);
                break;
            case 'sink_write':
                view.setInt32(base + 0, 2, true);
                view.setInt32(base + 8, inst.at, true);
                view.setInt32(base + 12, inst.bytes.byteLength, true);
                view.setInt32(base + 16, payloadCursor, true);
                buf.set(inst.bytes, payloadCursor);
                payloadCursor += inst.bytes.byteLength;
                break;
            case 'source_copy':
                view.setInt32(base + 0, 3, true);
                view.setInt32(base + 4, inst.sourceIndex, true);
                view.setInt32(base + 8, inst.offset, true);
                view.setInt32(base + 12, inst.len, true);
                view.setInt32(base + 16, inst.at, true);
                break;
            case 'sink_read':
                view.setInt32(base + 0, 4, true);
                view.setInt32(base + 8, inst.offset, true);
                view.setInt32(base + 12, inst.len, true);
                break;
            case 'source_len':
                view.setInt32(base + 0, 5, true);
                view.setInt32(base + 4, inst.sourceIndex, true);
                break;
        }
    }
    return buf;
}

function decodeProbeOutput(instructions: readonly TProbeInstruction[], output: Uint8Array) {
    const view = new DataView(output.buffer, output.byteOffset, output.byteLength);
    let cursor = 0;
    return instructions.map((inst) => {
        const status = view.getInt32(cursor, true);
        cursor += 4;
        if (inst.op === 'source_read' || inst.op === 'sink_read') {
            if (status === 0) {
                const bytes = output.slice(cursor, cursor + inst.len);
                cursor += inst.len;
                return { op: inst.op, status, bytes };
            }
            return { op: inst.op, status, bytes: new Uint8Array(0) };
        }
        if (inst.op === 'source_len') {
            const length = view.getFloat64(cursor, true);
            cursor += 8;
            return { op: inst.op, status, length };
        }
        return { op: inst.op, status };
    });
}

describe('pdfPageOpsWasmRunner command-local LRU read block cache & invalidation invariants', () => {
    const probeModule = buildHostIoProbeWasmModule();
    let tempDir = '';

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, { recursive: true, force: true });
            tempDir = '';
        }
    });

    it('counts one block fill, a cached overlapping read, and an observed short positional read', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-telemetry-'));
        const path = join(tempDir, 'input.bin');
        writeFileSync(path, Buffer.alloc(70, 0x41));
        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 4 });
        const fd = openSync(path, 'r');
        const telemetry = new WasmJobCollector();
        runner.attachRequestTelemetry?.(telemetry);
        try {
            const io: IHostIoContext = { sources: [{ path, fd, len: 70 }], extraOpenOrder: [], sink: null, memory: null };
            const script: TProbeInstruction[] = [
                { op: 'source_read', sourceIndex: 0, offset: 4, len: 16 },
                { op: 'source_read', sourceIndex: 0, offset: 12, len: 16 },
                { op: 'source_read', sourceIndex: 0, offset: 64, len: 6 },
            ];
            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(results.map(({ status, bytes }) => [status, bytes?.byteLength])).toEqual([
                [0, 16],
                [0, 16],
                [0, 6],
            ]);
            expect(telemetry.summary().io).toEqual({
                hostReadCalls: 3,
                hostReadBytes: 38,
                hostWriteCalls: 0,
                hostWriteBytes: 0,
                physicalReadCalls: 3,
                physicalReadBytes: 70,
                physicalWriteCalls: 0,
                physicalWriteBytes: 0,
                readAheadBytes: 48,
                overlapReadBytes: 8,
            });
        } finally {
            closeSync(fd);
            runner.dispose();
        }
    });

    it('never leaks cached bytes across separate commands (command-local isolation)', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-isolation-'));
        const filePath = join(tempDir, 'doc.bin');
        writeFileSync(filePath, Buffer.from('AAAA-1111-initial-content', 'ascii'));

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 4 });
        const fd = openSync(filePath, 'r');
        try {
            const io: IHostIoContext = {
                sources: [{ fd, len: 25, path: filePath }],
                extraOpenOrder: [],
                sink: null,
                memory: null,
            };
            const script: TProbeInstruction[] = [{ op: 'source_read', sourceIndex: 0, offset: 0, len: 9 }];
            const r1 = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(r1[0]!.bytes)).toBe('AAAA-1111');

            // Modify the file on disk between commands.
            writeFileSync(filePath, Buffer.from('BBBB-2222-updated-content', 'ascii'));

            const r2 = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(r2[0]!.bytes)).toBe('BBBB-2222');
        } finally {
            closeSync(fd);
            runner.dispose();
        }
    });

    it('invalidates overlapping blocks on evb_host_sink_write across in-place, hardlink, and symlink aliases', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-write-alias-'));
        const realPath = join(tempDir, 'real.bin');
        const hardlinkPath = join(tempDir, 'hardlink.bin');
        const symlinkPath = join(tempDir, 'symlink.bin');
        const initial = Buffer.alloc(256, 0x41); // 'A' * 256
        writeFileSync(realPath, initial);
        linkSync(realPath, hardlinkPath);
        symlinkSync(realPath, symlinkPath);

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 8 });
        try {
            for (const sourceAliasPath of [realPath, hardlinkPath, symlinkPath]) {
                writeFileSync(realPath, Buffer.alloc(256, 0x41));
                const srcFd = openSync(sourceAliasPath, 'r');
                const sinkFd = openSync(realPath, 'r+');
                try {
                    const io: IHostIoContext = {
                        sources: [{ fd: srcFd, len: 256, path: sourceAliasPath }],
                        extraOpenOrder: [],
                        sink: {
                            fd: sinkFd,
                            path: realPath,
                            inPlace: true,
                            originalLen: 256,
                            baseSourceLen: 0,
                            baseCopied: true,
                            writtenAny: false,
                            maxLen: 256,
                        },
                        memory: null,
                    };
                    const patch = new TextEncoder().encode('PATCHED-ACROSS-64B-BOUNDARY!!');
                    // Overlap spans block 0 [0..64) and block 1 [64..128) at offset 50..79.
                    const script: TProbeInstruction[] = [
                        { op: 'source_read', sourceIndex: 0, offset: 48, len: 36 },
                        { op: 'sink_write', at: 50, bytes: patch },
                        { op: 'source_read', sourceIndex: 0, offset: 48, len: 36 },
                    ];
                    const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
                    expect(new TextDecoder().decode(results[0]!.bytes)).toBe('A'.repeat(36));
                    expect(results[1]!.status).toBe(0);
                    expect(new TextDecoder().decode(results[2]!.bytes)).toBe(`AA${new TextDecoder().decode(patch)}AAAAA`);
                } finally {
                    closeSync(srcFd);
                    closeSync(sinkFd);
                }
            }
        } finally {
            runner.dispose();
        }
    });

    it('invalidates cached partial tail block and source length on extension past EOF', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-extend-'));
        const filePath = join(tempDir, 'extend.bin');
        writeFileSync(filePath, Buffer.from('0123456789', 'ascii')); // 10 bytes

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 4 });
        const srcFd = openSync(filePath, 'r');
        const sinkFd = openSync(filePath, 'r+');
        try {
            const io: IHostIoContext = {
                sources: [{ fd: srcFd, len: 10, path: filePath }],
                extraOpenOrder: [],
                sink: {
                    fd: sinkFd,
                    path: filePath,
                    inPlace: true,
                    originalLen: 10,
                    baseSourceLen: 0,
                    baseCopied: true,
                    writtenAny: false,
                    maxLen: 10,
                },
                memory: null,
            };
            const tail = new TextEncoder().encode('TAIL!');
            const script: TProbeInstruction[] = [
                // Populates partial tail block 0 (validLen=10).
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 10 },
                // Write at offset 20 (extends with zero-fill [10..20) + 'TAIL!' [20..25)).
                { op: 'sink_write', at: 20, bytes: tail },
                // Length must reflect new 25-byte size.
                { op: 'source_len', sourceIndex: 0 },
                // Reading across [8..25) must see '89' + 10 NULs + 'TAIL!'.
                { op: 'source_read', sourceIndex: 0, offset: 8, len: 17 },
            ];
            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(results[0]!.bytes)).toBe('0123456789');
            expect(results[1]!.status).toBe(0);
            expect(results[2]!.length).toBe(25);
            expect(results[3]!.status).toBe(0);
            expect(results[3]!.bytes).toEqual(Uint8Array.from([0x38, 0x39, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, ...tail]));
        } finally {
            closeSync(srcFd);
            closeSync(sinkFd);
            runner.dispose();
        }
    });

    it('invalidates cached blocks on truncating w+ sink open aliasing a source', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-truncate-'));
        const filePath = join(tempDir, 'trunc.bin');
        writeFileSync(filePath, Buffer.from('OLD-CONTENT-LONGER-THAN-NEW-BYTES', 'ascii'));

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 4 });
        const srcFd = openSync(filePath, 'r');
        try {
            const io: IHostIoContext = {
                sources: [{ fd: srcFd, len: 33, path: filePath }],
                extraOpenOrder: [],
                sink: {
                    fd: null, // lazily opened with 'w+' (truncates filePath to 0!)
                    path: filePath,
                    inPlace: false,
                    originalLen: 0,
                    baseSourceLen: 0,
                    baseCopied: false,
                    writtenAny: false,
                    maxLen: 0,
                },
                memory: null,
            };
            const replacement = new TextEncoder().encode('SHORT');
            const script: TProbeInstruction[] = [
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 11 },
                { op: 'sink_write', at: 0, bytes: replacement },
                // Reading past new 5-byte EOF must fail (-1), never return stale cached bytes.
                { op: 'source_read', sourceIndex: 0, offset: 5, len: 6 },
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 5 },
                { op: 'source_len', sourceIndex: 0 },
            ];
            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(results[0]!.bytes)).toBe('OLD-CONTENT');
            expect(results[1]!.status).toBe(0);
            expect(results[2]!.status).toBe(-1);
            expect(results[3]!.status).toBe(0);
            expect(new TextDecoder().decode(results[3]!.bytes)).toBe('SHORT');
            expect(results[4]!.length).toBe(5);
            if (io.sink?.fd !== null && io.sink?.fd !== undefined) {
                closeSync(io.sink.fd);
            }
        } finally {
            closeSync(srcFd);
            runner.dispose();
        }
    });

    it('ensures post-write readback validation (evb_host_sink_read) always reads real OS bytes', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-readback-'));
        const sourcePath = join(tempDir, 'source-other-inode.bin');
        const sinkPath = join(tempDir, 'sink-real-inode.bin');
        writeFileSync(sourcePath, Buffer.from('SOURCE-CONFLICT-BYTES-0123456789', 'ascii'));
        writeFileSync(sinkPath, Buffer.from('SINK-ORIGINAL-BYTES-9876543210!!', 'ascii'));

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 4 });
        const srcFd = openSync(sourcePath, 'r');
        const sinkFd = openSync(sinkPath, 'r+');
        try {
            const io: IHostIoContext = {
                sources: [{ fd: srcFd, len: 32, path: sourcePath }],
                extraOpenOrder: [],
                sink: {
                    fd: sinkFd,
                    path: sinkPath,
                    inPlace: true,
                    originalLen: 32,
                    baseSourceLen: 0,
                    baseCopied: true,
                    writtenAny: false,
                    maxLen: 32,
                },
                memory: null,
            };
            const revision = new TextEncoder().encode('\n%INCREMENTAL-REVISION\n%%EOF\n');
            const script: TProbeInstruction[] = [
                // Warm source block 0 with conflicting bytes at offset 0 (no write invalidation!).
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 32 },
                // Reading offset 0 from sink must return sink's own OS bytes, never source's cache.
                { op: 'sink_read', offset: 0, len: 32 },
                // Append to sink and read back via evb_host_sink_read.
                { op: 'sink_write', at: 32, bytes: revision },
                { op: 'sink_read', offset: 32, len: revision.byteLength },
            ];
            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(results[0]!.bytes)).toBe('SOURCE-CONFLICT-BYTES-0123456789');
            expect(results[1]!.status).toBe(0);
            expect(new TextDecoder().decode(results[1]!.bytes)).toBe('SINK-ORIGINAL-BYTES-9876543210!!');
            expect(results[2]!.status).toBe(0);
            expect(results[3]!.status).toBe(0);
            expect(results[3]!.bytes).toEqual(revision);
            expect(readFileSync(sinkPath).subarray(32)).toEqual(Buffer.from(revision));
        } finally {
            closeSync(srcFd);
            closeSync(sinkFd);
            runner.dispose();
        }
    });

    it('invalidates cached blocks on extra-source FD eviction within the same command', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-fd-evict-'));
        const sources: IHostIoContext['sources'] = [];
        for (let i = 0; i <= 18; i += 1) {
            const p = join(tempDir, `src-${i}.bin`);
            writeFileSync(p, Buffer.from(`SRC-${String(i).padStart(2, '0')}-INITIAL`, 'ascii'));
            sources.push({ fd: i === 0 ? openSync(p, 'r') : null, len: null, path: p });
        }
        // Sink aliases source 1 so mutating sink after source 1 is evicted must still leave
        // source 1 reading fresh bytes when source 1 is reopened later in the same command.
        const sinkFd = openSync(sources[1]!.path, 'r+');
        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 32 });
        const io: IHostIoContext = {
            sources,
            extraOpenOrder: [],
            sink: {
                fd: sinkFd,
                path: sources[1]!.path,
                inPlace: true,
                originalLen: 14,
                baseSourceLen: 0,
                baseCopied: true,
                writtenAny: false,
                maxLen: 14,
            },
            memory: null,
        };
        try {
            // Read source 1 (opens fd, caches block), then read sources 2..18 (evicts source 1 fd
            // and invalidates source 1 cache), mutate source 1 via sink_write, then re-read source 1.
            const script: TProbeInstruction[] = [{ op: 'source_read', sourceIndex: 1, offset: 0, len: 14 }];
            for (let i = 2; i <= 18; i += 1) {
                script.push({ op: 'source_read', sourceIndex: i, offset: 0, len: 14 });
            }
            const updated = new TextEncoder().encode('SRC-01-UPDATED');
            script.push({ op: 'sink_write', at: 0, bytes: updated });
            script.push({ op: 'source_len', sourceIndex: 1 });
            script.push({ op: 'source_read', sourceIndex: 1, offset: 0, len: 14 });

            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(results[0]!.bytes)).toBe('SRC-01-INITIAL');
            expect(results.at(-2)!.length).toBe(14);
            expect(new TextDecoder().decode(results.at(-1)!.bytes)).toBe('SRC-01-UPDATED');
        } finally {
            closeSync(sinkFd);
            for (const entry of io.sources) {
                if (entry.fd !== null) {
                    closeSync(entry.fd);
                }
            }
            runner.dispose();
        }
    });

    it('invalidates aliased source blocks even when evb_host_source_copy fails after writing one chunk', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-partial-copy-'));
        const chunkBytes = 4 * 1024 * 1024;
        const targetPath = join(tempDir, 'target.bin');
        const donorPath = join(tempDir, 'donor.bin');
        writeFileSync(targetPath, Buffer.alloc(chunkBytes + 16, 0x41)); // 'A'
        writeFileSync(donorPath, Buffer.alloc(chunkBytes + 16, 0x5a)); // 'Z'

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 8 });
        const telemetry = new WasmJobCollector();
        runner.attachRequestTelemetry?.(telemetry);
        const targetFd = openSync(targetPath, 'r');
        const sinkFd = openSync(targetPath, 'r+');
        const io: IHostIoContext = {
            sources: [
                { fd: targetFd, len: chunkBytes + 16, path: targetPath },
                { fd: null, len: null, path: donorPath },
            ],
            extraOpenOrder: [],
            sink: {
                fd: sinkFd,
                path: targetPath,
                inPlace: true,
                originalLen: chunkBytes + 16,
                baseSourceLen: 0,
                baseCopied: true,
                writtenAny: false,
                maxLen: chunkBytes + 16,
            },
            memory: null,
        };
        try {
            const script: TProbeInstruction[] = [
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 16 },
                // Request more bytes than donor has so chunk 1 (4 MiB of 'Z') writes to aliased sink
                // and chunk 2 fails EOF (-1).
                { op: 'source_copy', sourceIndex: 1, offset: 0, len: chunkBytes + 64, at: 0 },
                // Must read the partially written 'Z' bytes from OS, never stale cached 'A's.
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 16 },
            ];
            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(results[0]!.bytes)).toBe('A'.repeat(16));
            expect(results[1]!.status).toBe(-1);
            expect(results[2]!.status).toBe(0);
            expect(new TextDecoder().decode(results[2]!.bytes)).toBe('Z'.repeat(16));
            expect(telemetry.summary().io).toMatchObject({
                hostReadCalls: 3,
                hostReadBytes: 32,
                hostWriteCalls: 1,
                physicalReadCalls: 5,
                physicalReadBytes: chunkBytes + 16 + 128,
                physicalWriteCalls: 1,
                physicalWriteBytes: chunkBytes,
                readAheadBytes: 96,
            });
        } finally {
            closeSync(targetFd);
            closeSync(sinkFd);
            if (io.sources[1]?.fd !== null && io.sources[1]?.fd !== undefined) {
                closeSync(io.sources[1].fd);
            }
            runner.dispose();
        }
    });

    it('counts sparse base-copy syscalls without inventing extra guest imports', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-page-ops-sparse-telemetry-'));
        const sourcePath = join(tempDir, 'source.bin');
        const outputPath = join(tempDir, 'output.bin');
        const fd = openSync(sourcePath, 'w+');
        const chunkBytes = 4 * 1024 * 1024;
        const baseBytes = 2 * chunkBytes;
        ftruncateSync(fd, baseBytes);
        writeSync(fd, Buffer.from('HEAD'), 0, 4, 0);
        const runner = createPdfPageOpsWasmRunner(probeModule);
        const telemetry = new WasmJobCollector();
        runner.attachRequestTelemetry?.(telemetry);
        const io: IHostIoContext = {
            sources: [{ fd, len: baseBytes, path: join(tempDir, 'unavailable-reflink-source.bin') }],
            extraOpenOrder: [],
            memory: null,
            sink: {
                fd: null,
                path: outputPath,
                inPlace: false,
                originalLen: 0,
                baseSourceLen: baseBytes,
                baseCopied: false,
                writtenAny: false,
                maxLen: 0,
            },
        };
        try {
            const writes: TProbeInstruction[] = [{ op: 'sink_write', at: baseBytes, bytes: new TextEncoder().encode('TAIL') }];
            const result = decodeProbeOutput(writes, runner.runFileRequest(encodeProbeScript(writes), io));
            expect(result[0]?.status).toBe(0);
            const bytes = readFileSync(outputPath);
            expect(bytes.length).toBe(baseBytes + 4);
            expect(bytes.subarray(0, 4).toString()).toBe('HEAD');
            expect(bytes.subarray(-4).toString()).toBe('TAIL');
            expect(telemetry.summary().io).toMatchObject({
                hostReadCalls: 0,
                hostWriteCalls: 1,
                hostWriteBytes: 4,
                physicalReadCalls: 2,
                physicalReadBytes: baseBytes,
                physicalWriteCalls: 2,
                physicalWriteBytes: chunkBytes + 4,
            });
        } finally {
            closeSync(fd);
            if (io.sink?.fd !== null && io.sink?.fd !== undefined) {
                closeSync(io.sink.fd);
            }
            runner.dispose();
        }
    });

    it('rejects a lazy non-in-place append whose staging path aliases source 0 without truncating or staling cache', async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-read-cache-lazy-alias-'));
        const sourcePath = join(tempDir, 'source.bin');
        const hardlinkSinkPath = join(tempDir, 'hardlink-sink.bin');
        writeFileSync(sourcePath, Buffer.from('PRESERVE-ORIGINAL-SOURCE', 'ascii'));
        linkSync(sourcePath, hardlinkSinkPath);

        const runner = createPdfPageOpsWasmRunner(probeModule, { readCacheBlockBytes: 64, readCacheMaxBlocks: 4 });
        const srcFd = openSync(sourcePath, 'r');
        const io: IHostIoContext = {
            sources: [{ fd: srcFd, len: 24, path: sourcePath }],
            extraOpenOrder: [],
            sink: {
                fd: null,
                path: hardlinkSinkPath,
                inPlace: false,
                originalLen: 0,
                baseSourceLen: 24,
                baseCopied: false,
                writtenAny: false,
                maxLen: 0,
            },
            memory: null,
        };
        try {
            const script: TProbeInstruction[] = [
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 24 },
                { op: 'sink_write', at: 24, bytes: new TextEncoder().encode('APPEND') },
                { op: 'source_len', sourceIndex: 0 },
                { op: 'source_read', sourceIndex: 0, offset: 0, len: 24 },
            ];
            const results = decodeProbeOutput(script, runner.runFileRequest(encodeProbeScript(script), io));
            expect(new TextDecoder().decode(results[0]!.bytes)).toBe('PRESERVE-ORIGINAL-SOURCE');
            expect(results[1]!.status).toBe(-1);
            expect(results[2]!.length).toBe(24);
            expect(new TextDecoder().decode(results[3]!.bytes)).toBe('PRESERVE-ORIGINAL-SOURCE');
            expect(readFileSync(sourcePath, 'ascii')).toBe('PRESERVE-ORIGINAL-SOURCE');
        } finally {
            closeSync(srcFd);
            if (io.sink?.fd !== null && io.sink?.fd !== undefined) {
                closeSync(io.sink.fd);
            }
            runner.dispose();
        }
    });
    it('zeroes the live guest input allocation for a sensitive frame', () => {
        const runner = createPdfPageOpsWasmRunner(probeModule);
        const io: IHostIoContext = { sources: [], extraOpenOrder: [], sink: null, memory: null };
        const script: TProbeInstruction[] = [{ op: 'source_len', sourceIndex: 0 }];
        const frame = encodeProbeScript(script);
        try {
            runner.runFileRequest(frame, io);
            // The probe uses a fixed input address and its free is a no-op.
            const readAllocation = () => new Uint8Array(io.memory!.buffer, 4096, frame.byteLength);
            expect(readAllocation()).toEqual(frame);
            runner.runFileRequest(frame, io, { wipeInput: true });
            expect(readAllocation()).toEqual(new Uint8Array(frame.byteLength));
        } finally {
            runner.dispose();
        }
    });
});

describe('Windows page-ops publication', () => {
    const probeModule = buildHostIoProbeWasmModule();

    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('rejects a case-only output alias when the file identity is unavailable', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'page-ops-win-alias-'));
        const inputPath = join(directory, 'Document.pdf');
        const outputPath = join(directory, 'document.PDF');
        vi.stubGlobal('process', { ...process, platform: 'win32' });
        vi.mocked(fs.statSync).mockImplementationOnce(() => {
            throw Object.assign(new Error('unavailable file identity'), { code: 'ENOENT' });
        });
        vi.mocked(fs.realpathSync).mockReturnValueOnce(inputPath).mockReturnValueOnce(outputPath);
        const runner = createPdfPageOpsWasmRunner(probeModule);
        try {
            expect(() => executeDesktopPageOpsRequest(runner, { kind: 'parseAnnotations', inputPath, outputPath, modifiedAt: '' })).toThrow(
                'Output path must not overwrite the input PDF',
            );
        } finally {
            runner.dispose();
            await rm(directory, { recursive: true, force: true });
        }
    });

    it.each([
        { name: 'succeeds on the fifth rename', codes: ['EPERM', 'EACCES', 'EBUSY', 'EPERM'], failure: undefined, attempts: 5 },
        { name: 'stops after five sharing violations', codes: Array<string>(5).fill('EBUSY'), failure: 'EBUSY', attempts: 5 },
        { name: 'fails immediately on a non-retryable rename', codes: ['EXDEV'], failure: 'EXDEV', attempts: 1 },
    ])('$name', async ({ codes, failure, attempts }) => {
        const tempDir = await mkdtemp(join(tmpdir(), 'page-ops-win-publish-'));
        const runner = createPdfPageOpsWasmRunner(probeModule);
        try {
            const inputPath = join(tempDir, 'input.pdf');
            const outputPath = join(tempDir, 'output.json');
            const stagedOutputPath = join(tempDir, 'stage.json');
            writeFileSync(inputPath, 'source PDF bytes');
            writeFileSync(outputPath, 'previous output');
            const script: TProbeInstruction[] = [{ op: 'sink_write', at: 0, bytes: new TextEncoder().encode('[]') }];
            const runProbe = runner.runFileRequest.bind(runner);
            vi.spyOn(runner, 'runFileRequest').mockImplementation((_request, io) => {
                const result = decodeProbeOutput(script, runProbe(encodeProbeScript(script), io));
                expect(result[0]?.status).toBe(0);
                const receipt = new Uint8Array(WRITTEN_HEADER.bytes);
                const view = new DataView(receipt.buffer);
                view.setUint32(WRITTEN_HEADER.kind, RESPONSE_WRITTEN, true);
                view.setFloat64(WRITTEN_HEADER.length, 2, true);
                return receipt;
            });

            vi.stubGlobal('process', { ...process, platform: 'win32' });
            vi.spyOn(Atomics, 'wait').mockReturnValue('timed-out');
            const rename = vi.mocked(fs.renameSync);
            rename.mockClear();
            for (const code of codes) {
                rename.mockImplementationOnce(() => {
                    throw Object.assign(new Error(code), { code });
                });
            }
            const publish = () =>
                executeDesktopPageOpsRequest(
                    runner,
                    {
                        kind: 'parseAnnotations',
                        inputPath,
                        outputPath,
                        modifiedAt: '',
                    },
                    { stagedOutputPath },
                );
            if (failure) {
                expect(publish).toThrow(failure);
                expect(readFileSync(outputPath, 'utf8')).toBe('previous output');
            } else {
                expect(publish()).toEqual({ written: true });
                expect(readFileSync(outputPath, 'utf8')).toBe('[]');
            }
            expect(rename).toHaveBeenCalledTimes(attempts);
            expect(fs.existsSync(stagedOutputPath)).toBe(false);
            expect(readFileSync(inputPath, 'utf8')).toBe('source PDF bytes');
        } finally {
            runner.dispose();
            await rm(tempDir, { recursive: true, force: true });
        }
    });
});

it.each([
    { baseMiB: 128, sessionId: 2, retainedMiB: 192 },
    { baseMiB: 256, sessionId: 3, retainedMiB: 320 },
])('keeps a session warm above the $baseMiB MiB base until close', async ({ baseMiB, sessionId, retainedMiB }) => {
    const MiB = 1024 * 1024;
    const path = new URL('../../fixtures/wasm/page-ops-missing-decoded.wasm', import.meta.url);
    const runner = createPdfPageOpsWasmRunner(new WebAssembly.Module(readFileSync(path)), {
        highWaterBytes: baseMiB * MiB,
        workerOwnsRetirement: true,
    });
    const root = await mkdtemp(join(tmpdir(), 'page-ops-session-limit-'));
    const inputPath = join(root, 'source.pdf');
    try {
        writeFileSync(inputPath, 'fixture source for session identity');
        runner.beginRequestMemorySample();
        executeDesktopPageOpsRequest(runner, {
            kind: 'inspectScanCleanupPdf',
            inputPath,
            sessionId,
            selector: { kind: 'pages', pages: [1] },
        });
        expect(runner.readWorkerMemoryDisposition()).toMatchObject({
            generation: 1,
            retainedLinearBytes: retainedMiB * MiB,
            retirementLimitBytes: baseMiB * 2 * MiB,
            retireWorker: false,
        });

        runner.beginRequestMemorySample();
        executeDesktopPageOpsRequest(runner, { kind: 'closeScanCleanupSession', sessionId });
        expect(runner.readWorkerMemoryDisposition()).toMatchObject({
            generation: 1,
            retainedLinearBytes: retainedMiB * MiB,
            retirementLimitBytes: baseMiB * MiB,
            retireWorker: true,
        });
    } finally {
        runner.dispose();
        await rm(root, { recursive: true, force: true });
    }
});
