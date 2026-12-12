import { afterEach, describe, expect, it } from 'vitest';
import { effectScope } from 'vue';
import { useDocumentPasswordPrompt } from '@app/modules/workspace-shell/composables/useDocumentPasswordPrompt';

describe('useDocumentPasswordPrompt', () => {
    afterEach(() => {
        useDocumentPasswordPrompt().cancelPasswordPrompt();
    });

    it('stays open while the password is checked and clears state when closed', async () => {
        const prompt = useDocumentPasswordPrompt();
        const pending = prompt.requestPassword('protected.pdf');

        expect(prompt.open.value).toBe(true);
        expect(prompt.fileName.value).toBe('protected.pdf');

        prompt.submitPassword('correct horse battery staple');

        await expect(pending).resolves.toBe('correct horse battery staple');
        expect(prompt.open.value).toBe(true);
        expect(prompt.checking.value).toBe(true);

        prompt.closePasswordPrompt(pending);

        expect(prompt.open.value).toBe(false);
        expect(prompt.checking.value).toBe(false);
        expect(prompt.fileName.value).toBe('');
        expect(prompt.errorMessage.value).toBeNull();
    });

    it('keeps the dialog open between a wrong password and the retry', async () => {
        const prompt = useDocumentPasswordPrompt();
        const firstAttempt = prompt.requestPassword('protected.pdf');
        prompt.submitPassword('wrong');
        await expect(firstAttempt).resolves.toBe('wrong');
        expect(prompt.open.value).toBe(true);

        const retryAttempt = prompt.requestPassword('protected.pdf', 'That password is incorrect. Try again.');
        expect(prompt.open.value).toBe(true);
        expect(prompt.checking.value).toBe(false);
        expect(prompt.errorMessage.value).toBe('That password is incorrect. Try again.');
        prompt.submitPassword('right');

        await expect(retryAttempt).resolves.toBe('right');
    });

    it('cancels a pending request when its scope is disposed', async () => {
        const scope = effectScope();
        const prompt = scope.run(() => useDocumentPasswordPrompt())!;
        const pending = prompt.requestPassword('protected.pdf');

        scope.stop();

        await expect(pending).resolves.toBeNull();
        expect(prompt.open.value).toBe(false);
    });
});
