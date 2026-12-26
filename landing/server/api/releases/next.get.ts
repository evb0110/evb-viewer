import { readPrerelease } from '../../utils/readPrerelease';

export default defineEventHandler((event) => readPrerelease(event, 'next'));
