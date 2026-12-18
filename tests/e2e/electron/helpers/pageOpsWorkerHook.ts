import { writeFileSync } from 'node:fs';

export interface IDesktopEngineResultHoldHookOptions {
    armedPath: string;
    heldPath: string;
    releasedPath: string;
    operations: readonly string[];
    consumeArmed?: boolean;
    onlyOnSuccess?: boolean;
}

/**
 * Installs a `NODE_OPTIONS=--require` hook in the Electron main process that
 * intercepts `evb-engine` child processes spawned by `electron/engine.ts`
 * (both direct and supervisor-wrapped, in `serve` or `run` mode) and holds
 * matching NDJSON result lines until `releasedPath` appears.
 */
export function writeDesktopEngineHoldHook(hookPath: string, options: IDesktopEngineResultHoldHookOptions) {
    const config = {
        armedPath: options.armedPath,
        heldPath: options.heldPath,
        releasedPath: options.releasedPath,
        operations: [...options.operations],
        consumeArmed: options.consumeArmed ?? false,
        onlyOnSuccess: options.onlyOnSuccess ?? false,
    };
    writeFileSync(
        hookPath,
        `
if (process.versions.electron && (process.type === 'browser' || process.type === 'utility')) {
    const hookPath = ${JSON.stringify(hookPath)};
    process.env.NODE_OPTIONS = (process.env.NODE_OPTIONS ?? '')
        .replace('--require=' + JSON.stringify(hookPath), '')
        .replace('--require=' + hookPath, '')
        .trim();
    if (process.type === 'browser') {
        const childProcess = require('node:child_process');
        const fs = require('node:fs');
        const path = require('node:path');
        const { PassThrough } = require('node:stream');
        const config = ${JSON.stringify(config)};
        const operationSet = new Set(config.operations);
        const engineBinaryPattern = /(?:^|[\\\\/])evb-engine(?:\\.exe)?$/iu;
        const origSpawn = childProcess.spawn;

        function isEngineSpawn(command, args) {
            if (typeof command === 'string' && engineBinaryPattern.test(command)) {
                return true;
            }
            return Array.isArray(args) && args.some((arg) => typeof arg === 'string' && engineBinaryPattern.test(arg));
        }

        function decodeChunk(chunk, encoding) {
            if (typeof chunk === 'string') {
                return chunk;
            }
            if (Buffer.isBuffer(chunk)) {
                return chunk.toString('utf8');
            }
            if (ArrayBuffer.isView(chunk)) {
                return Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength).toString('utf8');
            }
            if (encoding && typeof chunk === 'string') {
                return chunk;
            }
            return '';
        }

        function resolveOperation(request) {
            if (!request || typeof request !== 'object' || !request.job || typeof request.job !== 'object') {
                return null;
            }
            if (request.job.kind === 'pdf-operation') {
                return typeof request.job.options?.operation === 'string' ? request.job.options.operation : null;
            }
            return typeof request.job.kind === 'string' ? request.job.kind : null;
        }

        childProcess.spawn = function hookedSpawn(command, args, spawnOptions) {
            const child = origSpawn.apply(this, arguments);
            if (!isEngineSpawn(command, args) || !child?.stdin || !child?.stdout) {
                return child;
            }
            const pendingRequests = [];
            let stdinBuffer = '';
            let insideStdin = false;

            function recordStdin(chunk, encoding) {
                const text = decodeChunk(chunk, encoding);
                if (!text) {
                    return;
                }
                stdinBuffer += text;
                let newline = stdinBuffer.indexOf('\\n');
                while (newline >= 0) {
                    const line = stdinBuffer.slice(0, newline).replace(/\\r$/u, '');
                    stdinBuffer = stdinBuffer.slice(newline + 1);
                    if (line.trim().length > 0) {
                        try {
                            pendingRequests.push(JSON.parse(line));
                        } catch {
                            pendingRequests.push(null);
                        }
                    }
                    newline = stdinBuffer.indexOf('\\n');
                }
            }

            const origWrite = child.stdin.write.bind(child.stdin);
            const origEnd = child.stdin.end.bind(child.stdin);
            child.stdin.write = function (chunk, encoding, cb) {
                if (!insideStdin) {
                    insideStdin = true;
                    try {
                        recordStdin(chunk, encoding);
                        return origWrite(chunk, encoding, cb);
                    } finally {
                        insideStdin = false;
                    }
                }
                return origWrite(chunk, encoding, cb);
            };
            child.stdin.end = function (chunk, encoding, cb) {
                if (!insideStdin) {
                    insideStdin = true;
                    try {
                        if (typeof chunk !== 'function' && chunk !== undefined) {
                            recordStdin(chunk, encoding);
                        }
                        return origEnd(chunk, encoding, cb);
                    } finally {
                        insideStdin = false;
                    }
                }
                return origEnd(chunk, encoding, cb);
            };

            const rawStdout = child.stdout;
            const proxyStdout = new PassThrough();
            Object.defineProperty(child, 'stdout', {
                value: proxyStdout,
                configurable: true,
                writable: true,
            });

            const origEmit = child.emit;
            const activeCleanups = new Set();
            let stdoutBuffer = '';
            let heldCount = 0;
            let rawEnded = false;
            let aborted = false;
            let deferredCloseArgs = null;

            function flushCloseIfReady() {
                if (heldCount === 0 && rawEnded && !proxyStdout.writableEnded && !proxyStdout.destroyed) {
                    proxyStdout.end();
                }
                if (heldCount === 0 && deferredCloseArgs !== null) {
                    const closeArgs = deferredCloseArgs;
                    deferredCloseArgs = null;
                    setImmediate(() => origEmit.call(child, 'close', ...closeArgs));
                }
            }

            function abortHeld() {
                if (aborted) {
                    return;
                }
                aborted = true;
                for (const cleanup of [...activeCleanups]) {
                    cleanup();
                }
                heldCount = 0;
                if (!proxyStdout.destroyed) {
                    proxyStdout.destroy();
                }
                if (deferredCloseArgs !== null) {
                    const closeArgs = deferredCloseArgs;
                    deferredCloseArgs = null;
                    origEmit.call(child, 'close', ...closeArgs);
                }
            }

            child.emit = function (event, ...eventArgs) {
                if (event === 'close' && heldCount > 0 && !aborted) {
                    deferredCloseArgs = eventArgs;
                    return false;
                }
                return origEmit.call(this, event, ...eventArgs);
            };

            const origKill = child.kill.bind(child);
            child.kill = function (...killArgs) {
                abortHeld();
                return origKill(...killArgs);
            };

            const commandSocket = Array.isArray(child.stdio) ? child.stdio[4] : null;
            if (commandSocket && typeof commandSocket.end === 'function') {
                const origSocketEnd = commandSocket.end.bind(commandSocket);
                commandSocket.end = function (chunk, encoding, cb) {
                    if (decodeChunk(chunk, encoding).startsWith('terminate')) {
                        abortHeld();
                    }
                    return origSocketEnd(chunk, encoding, cb);
                };
            }

            function waitForRelease(onRelease) {
                let done = false;
                let watcher = null;
                const timer = setInterval(check, 50);
                timer.unref?.();
                const cleanup = () => {
                    if (done) {
                        return;
                    }
                    done = true;
                    clearInterval(timer);
                    try {
                        watcher?.close();
                    } catch {
                        // Ignore watcher close errors during shutdown.
                    }
                    activeCleanups.delete(cleanup);
                };
                function check() {
                    if (!done && fs.existsSync(config.releasedPath)) {
                        cleanup();
                        onRelease();
                    }
                }
                activeCleanups.add(cleanup);
                try {
                    watcher = fs.watch(path.dirname(config.releasedPath), check);
                    watcher.unref?.();
                } catch {
                    // Fallback interval above still observes release.
                }
                check();
            }

            function handleStdoutLine(line) {
                let event = null;
                try {
                    event = JSON.parse(line);
                } catch {
                    event = null;
                }
                if (event && (event.type === 'result' || event.type === 'error')) {
                    const request = pendingRequests.shift();
                    const operation = resolveOperation(request);
                    const matchesOperation = operation !== null && operationSet.has(operation);
                    const matchesOutcome = !config.onlyOnSuccess || event.type === 'result';
                    if (matchesOperation && matchesOutcome && !aborted && fs.existsSync(config.armedPath)) {
                        if (config.consumeArmed) {
                            try {
                                fs.rmSync(config.armedPath, { force: true });
                            } catch {
                                // Ignore concurrent removal.
                            }
                        }
                        fs.writeFileSync(config.heldPath, String(operation));
                        heldCount += 1;
                        waitForRelease(() => {
                            heldCount = Math.max(0, heldCount - 1);
                            if (!aborted && !proxyStdout.destroyed && !proxyStdout.writableEnded) {
                                proxyStdout.write(line + '\\n');
                            }
                            flushCloseIfReady();
                        });
                        return;
                    }
                }
                if (!aborted && !proxyStdout.destroyed && !proxyStdout.writableEnded) {
                    proxyStdout.write(line + '\\n');
                }
            }

            rawStdout.on('data', (chunk) => {
                stdoutBuffer += decodeChunk(chunk);
                let newline = stdoutBuffer.indexOf('\\n');
                while (newline >= 0) {
                    const line = stdoutBuffer.slice(0, newline).replace(/\\r$/u, '');
                    stdoutBuffer = stdoutBuffer.slice(newline + 1);
                    handleStdoutLine(line);
                    newline = stdoutBuffer.indexOf('\\n');
                }
            });
            rawStdout.once('end', () => {
                if (stdoutBuffer.length > 0) {
                    const trailing = stdoutBuffer.replace(/\\r$/u, '');
                    stdoutBuffer = '';
                    handleStdoutLine(trailing);
                }
                rawEnded = true;
                flushCloseIfReady();
            });
            rawStdout.on('error', (error) => {
                proxyStdout.emit('error', error);
            });

            return child;
        };
        require('node:module').syncBuiltinESMExports();
    }
}
`,
    );
    return { NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --require=${JSON.stringify(hookPath)}`.trim() };
}
