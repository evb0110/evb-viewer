import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import { useCombinePdfQueue } from '@app/modules/combine/useCombinePdfQueue';

function makeFile(name: string) {
    return new File(['data'], name, { type: name.endsWith('.pdf') ? 'application/pdf' : 'image/png' });
}

describe('useCombinePdfQueue', () => {
    it('preserves order, reports unsupported files, and allows intentional duplicates', () => {
        const duplicate = new File(['pdf'], 'same.pdf', { type: 'application/pdf' });
        const unsupported = new File(['text'], 'notes.txt', { type: 'text/plain' });
        const files = ref([duplicate]);
        const queue = useCombinePdfQueue({
            files,
            isMutationLocked: ref(false),
            isSupported: (file) => file.name.endsWith('.pdf'),
            toQueueItem: (file) => file,
        });
        queue.addFiles([duplicate, unsupported]);

        expect(files.value).toEqual([duplicate, duplicate]);
        expect(queue.lastRejectedCount.value).toBe(1);
    });

    it('sorts a multi-file batch in natural filename order while keeping later additions behind earlier files', () => {
        const files = ref<File[]>([]);
        const queue = useCombinePdfQueue({
            files,
            isMutationLocked: ref(false),
            isSupported: (file) => file.name.endsWith('.png') || file.name.endsWith('.jpg'),
            toQueueItem: (file) => file,
        });

        queue.addFiles([
            makeFile('page 10.png'),
            makeFile('page 2.png'),
            makeFile('page 1.png'),
            makeFile('scan 2.png'),
            makeFile('scan.png'),
            makeFile('scan.jpg'),
        ]);
        expect(files.value.map((file) => file.name)).toEqual([
            'page 1.png',
            'page 2.png',
            'page 10.png',
            'scan.jpg',
            'scan.png',
            'scan 2.png',
        ]);

        // Manual reorder and earlier batch order must stay ahead of a later batch.
        queue.moveFile(0, 2);
        queue.addFiles([makeFile('page 11.png'), makeFile('page 3.png'), makeFile('IMG_002.jpg'), makeFile('img_10.jpg')]);
        expect(files.value.map((file) => file.name)).toEqual([
            'page 2.png',
            'page 10.png',
            'page 1.png',
            'scan.jpg',
            'scan.png',
            'scan 2.png',
            'IMG_002.jpg',
            'img_10.jpg',
            'page 3.png',
            'page 11.png',
        ]);
    });
});
