import * as v from 'valibot';
import { readPrerelease } from '../../utils/readPrerelease';

const target = v.picklist(['mac', 'all']);

export default defineEventHandler((event) => {
    const parsed = v.safeParse(target, getQuery(event).platform);
    if (!parsed.success) {
        throw createError({ statusCode: 400, statusMessage: 'Expected mac or all' });
    }
    return readPrerelease(event, parsed.output);
});
