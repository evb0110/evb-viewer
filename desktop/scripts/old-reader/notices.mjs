#!/usr/bin/env node
// Changes and reads a list of kept originals with the code of the released Electron app, for the tests of
// `desktop/src/store/kept_notices.rs`. The list lies in the folder EVB_OLD_READER_USER_DATA names. From `desktop/`:
//
//   node --import ./scripts/old-reader/register.mjs scripts/old-reader/notices.mjs remember PDF COPY
//   node --import ./scripts/old-reader/register.mjs scripts/old-reader/notices.mjs find|forget PDF
import { findKeptOriginal, forgetKeptOriginal, rememberKeptOriginal } from './generated/notices.mjs';

const actions = { remember: rememberKeptOriginal, find: findKeptOriginal, forget: forgetKeptOriginal };
const [action, ...paths] = process.argv.slice(2);
process.stdout.write((await actions[action](...paths)) ?? '');
