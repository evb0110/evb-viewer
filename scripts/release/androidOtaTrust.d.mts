import type { KeyObject } from 'node:crypto';

export function parseAndroidOtaTrust(pins: string): Map<string, KeyObject>;
