import type { BrowserWindow } from 'electron';

type TWindowClosedListener = () => void;

interface IWindowClosedRegistration {
    listener: TWindowClosedListener;
}

interface IWindowClosedSubscription {
    registrations: Set<IWindowClosedRegistration>;
    handleClosed: () => void;
}

const subscriptionsByWindow = new WeakMap<BrowserWindow, IWindowClosedSubscription>();

/**
 * Registers a callback for a BrowserWindow's `closed` event through one
 * underlying `window.once('closed', ...)` listener so multiple subsystems do
 * not exceed Node's EventEmitter listener limit. Each registration owns an
 * independent disposer, listeners run synchronously in registration order, and
 * if any throw, every remaining listener still runs before rethrowing.
 */
export function onWindowClosed(window: BrowserWindow, listener: TWindowClosedListener): () => void {
    if (window.isDestroyed?.()) {
        return () => {};
    }

    let subscription = subscriptionsByWindow.get(window);
    if (!subscription) {
        const registrations = new Set<IWindowClosedRegistration>();
        const handleClosed = () => {
            subscriptionsByWindow.delete(window);
            const snapshot = [...registrations];
            registrations.clear();
            const errors: unknown[] = [];
            for (const registration of snapshot) {
                try {
                    registration.listener();
                } catch (error) {
                    errors.push(error);
                }
            }
            if (errors.length === 1) {
                throw errors[0];
            }
            if (errors.length > 1) {
                throw new AggregateError(errors, 'Multiple BrowserWindow closed listeners threw');
            }
        };
        subscription = {
            registrations,
            handleClosed,
        };
        subscriptionsByWindow.set(window, subscription);
        window.once('closed', handleClosed);
    }

    const registration: IWindowClosedRegistration = { listener };
    subscription.registrations.add(registration);

    return () => {
        const current = subscriptionsByWindow.get(window);
        if (current !== subscription) {
            return;
        }
        current.registrations.delete(registration);
        if (current.registrations.size === 0) {
            subscriptionsByWindow.delete(window);
            if (typeof window.removeListener === 'function') {
                window.removeListener('closed', current.handleClosed);
            }
        }
    };
}
