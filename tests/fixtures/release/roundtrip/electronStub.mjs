// The `electron` module a round-trip child sees instead of Electron. The legacy store, settings and recent-files code
// runs unchanged in plain Node: only the few host lookups it makes at this layer are answered, all from the sandbox the
// parent passed in the environment. Anything else throws, so a legacy code path that needs a real window, IPC or a
// path outside the sandbox fails loudly instead of resolving the person's profile.

/** @param {string} name */
function sandboxPath(name) {
    const paths = {
        userData: process.env.RT_USER_DATA,
        appData: process.env.RT_APP_DATA,
        home: process.env.HOME,
        temp: process.env.TMPDIR,
    };
    const value = /** @type {Record<string, string | undefined>} */ (paths)[name];
    if (!value) {
        throw new Error(`The round-trip sandbox does not provide app.getPath(${JSON.stringify(name)})`);
    }
    return value;
}

export const app = {
    isPackaged: false,
    getPath: sandboxPath,
    getVersion: () => '0.0.0-roundtrip',
    getName: () => 'evb-viewer-roundtrip',
    on: () => app,
    once: () => app,
};

export const webContents = {
    fromId: () => undefined,
    getAllWebContents: () => [],
};

export const BrowserWindow = {
    getAllWindows: () => [],
    fromWebContents: () => null,
};

export default { app, webContents, BrowserWindow };
