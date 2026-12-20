// The part of Electron's API the store and publication modules touch, for the old-reader check only.
import { tmpdir } from 'node:os';

const userData = () => process.env.EVB_OLD_READER_USER_DATA ?? tmpdir();

export const app = { getPath: userData, isPackaged: false, name: 'evb-old-reader-check' };
export const BrowserWindow = { getAllWindows: () => [] };
export const webContents = { fromId: () => undefined };
export default { app, BrowserWindow, webContents };
