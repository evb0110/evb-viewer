// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h } from 'vue';
import AboutPage from '@app/pages/about.vue';

const mocks = vi.hoisted(() => ({
    translations: {
        'app.title': 'EVB Viewer',
        'about.eyebrow': 'Application',
        'about.title': 'About EVB Viewer',
        'about.version': 'Version {version}',
        'about.acknowledgementsHeading': 'Acknowledgements',
        'about.sentryAcknowledgement.message': 'Thank you to Sentry for supporting EVB Viewer through its open-source program.',
        'about.sentryAcknowledgement.linkLabel': 'Learn about Sentry for Open Source',
        'about.sentryAcknowledgement.privacyNotice':
            'The Sentry acknowledgement is bundled with EVB Viewer and does not contact Sentry. Error diagnostics are controlled separately in Privacy settings.',
        'about.legalHeading': 'Legal',
        'about.licenseLinkLabel': 'License',
        'about.thirdPartyNoticesLinkLabel': 'Third-party notices',
        'about.privacyPolicyLinkLabel': 'Privacy policy',
        'about.backToViewer': 'Back to viewer',
    } as Record<string, string>,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string>) => {
            const message = mocks.translations[key] ?? key;
            return Object.entries(params ?? {}).reduce((translated, [name, value]) => translated.replace(`{${name}}`, value), message);
        },
    }),
}));
vi.mock('@app/composables/useRuntimeEnvironment', () => ({
    useRuntimeEnvironment: () => ({ isDesktopRuntime: { value: false } }),
}));

const NuxtLinkStub = defineComponent({
    props: {
        to: {
            type: String,
            required: true,
        },
    },
    setup:
        (props, { slots }) =>
        () =>
            h('a', { href: props.to }, slots.default?.()),
});
const IconStub = defineComponent({ setup: () => () => h('span', { 'aria-hidden': 'true' }) });
const activeUnmounts = new Set<() => void>();

function mountPage() {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(AboutPage);
    app.component('NuxtLink', NuxtLinkStub);
    app.component('AppIcon', IconStub);
    app.component(
        'AppBadge',
        defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('small', slots.default?.()),
        }),
    );
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return host;
}

const APP_VERSION = '1.2.3+0123456789ab';

beforeEach(() => {
    vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
    vi.stubGlobal('useHead', vi.fn());
    vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: APP_VERSION } }));
});

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    vi.clearAllMocks();
    vi.unstubAllGlobals();
});

describe('About and Acknowledgements page', () => {
    it('lets the browser open the acknowledgement link', () => {
        const hosted = mountPage();
        const hostedLink = hosted.querySelector<HTMLAnchorElement>('a[href="https://sentry.io/for/open-source/"]')!;
        const hostedClick = new MouseEvent('click', {
            bubbles: true,
            cancelable: true,
        });
        expect(hostedLink.target).toBe('_blank');
        expect(hostedLink.relList.contains('noopener')).toBe(true);
        expect(hostedLink.relList.contains('noreferrer')).toBe(true);
        hostedLink.dispatchEvent(hostedClick);

        expect(hostedClick.defaultPrevented).toBe(false);
    });

    it('labels the installed nightly build, independent of the user’s update preference', () => {
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: '1.2.3-nightly.20261215.3' } }));
        expect(mountPage().querySelector('.about-version small')?.textContent).toBe('updates.nightly');
    });
});
