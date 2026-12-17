// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import AssistantMarkdown from '@app/modules/agent-panel/components/AssistantMarkdown.vue';
import { highlightAssistantCode } from '@app/modules/agent-panel/utils/highlightAssistantCode';

vi.mock('@app/composables/useTypedI18n', () => ({ useTypedI18n: () => ({ t: (key: string) => key }) }));

const unmounts: Array<() => void> = [];
afterEach(() => {
    unmounts.splice(0).forEach((unmount) => unmount());
});

function render(text: string, onCopy?: (id: string, code: string) => void) {
    const props = reactive({
        text,
        copyScope: 'answer',
        onCopy,
    });
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(defineComponent({ setup: () => () => h(AssistantMarkdown, props) }));
    app.component(
        'AppButton',
        defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { attrs }) =>
                () =>
                    h('button', { ...attrs, type: 'button' }),
        }),
    );
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
    });
    return {
        host,
        props,
    };
}

function cellTexts(host: HTMLElement, selector: string) {
    return [...host.querySelectorAll(selector)].map((cell) => cell.textContent);
}

describe('assistant message rendering', () => {
    it('renders inline code, strong, emphasis and safe links as elements', () => {
        const { host } = render(
            'Use `smth` in **Eine kleine Grammatik** by *Muster* and [Docs](https://example.com/docs?a=1&amp;b=2). A &amp; B &#169; &#x1F600; &amp;copy; `&amp;` \\&amp;. <code>&amp;&amp;copy;</code>',
        );
        expect(host.querySelector('code')?.textContent).toBe('smth');
        expect(host.querySelector('strong')?.textContent).toBe('Eine kleine Grammatik');
        expect(host.querySelector('em')?.textContent).toBe('Muster');
        const link = host.querySelector('a');
        expect(link?.getAttribute('href')).toBe('https://example.com/docs?a=1&b=2');
        expect(link?.getAttribute('rel')).toBe('noopener noreferrer');
        expect(host.textContent).toBe(
            'Use smth in Eine kleine Grammatik by Muster and Docs. A & B © 😀 &copy; &amp; &amp;. <code>&amp;&amp;copy;</code>',
        );
    });

    it('renders fenced code with its language and copies exactly the code text', () => {
        const copy = vi.fn();
        const code = 'const value = 1;\n| a | b |\n| --- | --- |\n| c | d |';
        const { host } = render('Before\n```js\n' + code + '\n```\nAfter', copy);
        expect(host.querySelector('pre')?.textContent).toBe(code);
        expect(host.querySelector('.markdown-code-header')?.textContent).toBe('js');
        expect(host.querySelector('table')).toBeNull();
        expect(cellTexts(host, '.assistant-markdown > p')).toEqual(['Before', 'After']);
        host.querySelector<HTMLButtonElement>('.markdown-code-header button')?.click();
        expect(copy).toHaveBeenCalledWith('answer:code-0', code);
    });

    it.each([
        ['<img src=x onerror=alert(1)> and <script>alert(1)</script>', 'img, script'],
        ['![remote](https://example.com/tracker.png)', 'img'],
    ])('keeps raw HTML and images as literal text: %s', (text, selector) => {
        const { host } = render(text);
        expect(host.querySelectorAll(`.assistant-markdown ${selector}`)).toHaveLength(0);
        expect(host.textContent).toContain(text.startsWith('!') ? 'remote' : text.replace(/\n/gu, ''));
    });

    it.each(['javascript:alert(1)', 'data:text/html,hi'])('drops a link with an unsafe scheme but keeps its label: %s', (href) => {
        const { host } = render(`[label](${href}) tail`);
        expect(host.querySelector('a')).toBeNull();
        expect(host.textContent).toBe('label tail');
    });

    it.each(['word [pending `code` tail](/docs) after', 'Before\n```js\n| a | b |\n```\nAfter'])(
        'renders every streamed prefix exactly as a fresh render of that text: %s',
        async (text) => {
            const streamed = render('');
            for (let end = 0; end <= text.length; end += 1) {
                const prefix = text.slice(0, end);
                streamed.props.text = prefix;
                await nextTick();
                const fresh = render(prefix);
                expect(streamed.host.innerHTML, 'prefix ' + end).toBe(fresh.host.innerHTML);
                unmounts.pop()?.();
            }
        },
    );

    it('syntax-highlights code as escaped text tokens without producing HTML', () => {
        const source = 'const unsafe = "<img onerror=alert(1)>"; // safe text';
        const tokens = highlightAssistantCode(source, 'ts');
        expect(tokens.map((token) => token.text).join('')).toBe(source);
        expect(tokens).toEqual(
            expect.arrayContaining([
                {
                    kind: 'keyword',
                    text: 'const',
                },
                {
                    kind: 'literal',
                    text: '"<img onerror=alert(1)>"',
                },
                {
                    kind: 'comment',
                    text: '// safe text',
                },
            ]),
        );
        const { host } = render('```ts\n' + source + '\n```');
        expect(host.querySelector('pre img')).toBeNull();
        expect(host.querySelector('pre')?.textContent).toBe(source);
    });
});
