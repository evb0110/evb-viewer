import type { ElementHandle, MouseButton, Page } from 'puppeteer-core';
import type { TApplicationMenuItemQuery } from '@electron/menu';
import { activateElectronMenuItem } from '@scripts/electron-run/activateElectronMenuItem';

// A person can only click what is on top. `element.click()` inside the page
// skips hit testing, pointer and mouse-down events, focus changes and the
// hover that precedes a real click, so it reaches buttons hidden under a
// dialog or scrolled out of their panel. These helpers find the point a
// person would aim at, bring it into view with the wheel the way a person
// would, wait until it stops moving, refuse a point another element covers,
// and click it with trusted CDP input.

interface IFoundTarget<TArg> {
    /** Self-contained page function; it runs in the page on every poll, so a re-rendered target is found again. */
    find: (arg: TArg) => Element | null | undefined;
    arg: TArg;
    description: string;
}

type TClickTarget = string | ElementHandle<Element> | IFoundTarget<unknown>;

interface IClickAsUserOptions {
    button?: MouseButton;
    count?: number;
    /** Time between press and release. */
    delay?: number;
    timeoutMs?: number;
}

interface IPointerStep {
    x: number;
    y: number;
    /** Wheel distances still needed to bring the target into its scroller; both 0 when it can be clicked. */
    deltaX: number;
    deltaY: number;
}

const DEFAULT_TIMEOUT_MS = 20_000;

function describeTarget(target: TClickTarget) {
    if (typeof target === 'string') {
        return target;
    }
    return 'description' in target ? target.description : 'element handle';
}

function findPointerStep(target: Element | string | null | undefined): IPointerStep | false {
    const candidates =
        typeof target === 'string' ? Array.from(document.querySelectorAll<HTMLElement>(target)) : target ? [target as HTMLElement] : [];
    const scrolls = (overflow: string) => overflow === 'auto' || overflow === 'scroll';
    const visibleBox = (element: HTMLElement) => {
        const rect = element.getBoundingClientRect();
        let left = Math.max(0, rect.left);
        let top = Math.max(0, rect.top);
        let right = Math.min(innerWidth, rect.right);
        let bottom = Math.min(innerHeight, rect.bottom);
        for (let parent = element.parentElement; parent; parent = parent.parentElement) {
            const style = getComputedStyle(parent);
            const box = parent.getBoundingClientRect();
            const scaleX = parent.offsetWidth ? box.width / parent.offsetWidth : 1;
            const scaleY = parent.offsetHeight ? box.height / parent.offsetHeight : 1;
            if (style.overflowX !== 'visible') {
                const contentLeft = box.left + parent.clientLeft * scaleX;
                left = Math.max(left, contentLeft);
                right = Math.min(right, contentLeft + parent.clientWidth * scaleX);
            }
            if (style.overflowY !== 'visible') {
                const contentTop = box.top + parent.clientTop * scaleY;
                top = Math.max(top, contentTop);
                bottom = Math.min(bottom, contentTop + parent.clientHeight * scaleY);
            }
        }
        return right > left && bottom > top
            ? {
                  left,
                  top,
                  right,
                  bottom,
              }
            : null;
    };
    // Aim inside the part the person can see, including all ancestor clips.
    // Prefer an already clickable match over scrolling another copy of it.
    for (const candidate of candidates) {
        if (!candidate.isConnected) {
            continue;
        }
        const box = visibleBox(candidate);
        if (!box) {
            continue;
        }
        const points: Array<[number, number]> = [[(box.left + box.right) / 2, (box.top + box.bottom) / 2]];
        if (candidate instanceof SVGElement) {
            const rect = candidate.getBoundingClientRect();
            for (const [rx, ry] of [
                [0.5, 0],
                [0, 0.5],
                [1, 0.5],
                [0.5, 1],
                [0.25, 0],
                [0.854, 0.854],
            ] as const) {
                const px = rect.left + rect.width * rx;
                const py = rect.top + rect.height * ry;
                if (px >= box.left && px <= box.right && py >= box.top && py <= box.bottom) {
                    points.push([px, py]);
                }
            }
        }
        for (const [x, y] of points) {
            const hit = document.elementFromPoint(x, y);
            if (hit && candidate.contains(hit)) {
                return {
                    x,
                    y,
                    deltaX: 0,
                    deltaY: 0,
                };
            }
        }
    }
    const distance = (start: number, end: number, boxStart: number, boxEnd: number) =>
        end > boxEnd ? end - boxEnd : start < boxStart ? start - boxStart : 0;
    for (const candidate of candidates) {
        if (!candidate.isConnected) {
            continue;
        }
        const rect = candidate.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) {
            continue;
        }
        let subject = candidate;
        for (let scroller = candidate.parentElement; scroller; scroller = scroller.parentElement) {
            const style = getComputedStyle(scroller);
            const scrollX = scrolls(style.overflowX) && scroller.scrollWidth > scroller.clientWidth;
            const scrollY = scrolls(style.overflowY) && scroller.scrollHeight > scroller.clientHeight;
            if (!scrollX && !scrollY) {
                continue;
            }
            const box = visibleBox(scroller);
            const subjectRect = subject.getBoundingClientRect();
            // A wheel over an offscreen panel reaches whatever is on screen
            // instead. Reveal that panel through its outer scroller first.
            subject = scroller;
            if (!box) {
                continue;
            }
            const deltaX = scrollX ? distance(subjectRect.left, subjectRect.right, box.left, box.right) : 0;
            const deltaY = scrollY ? distance(subjectRect.top, subjectRect.bottom, box.top, box.bottom) : 0;
            if (deltaX === 0 && deltaY === 0) {
                continue;
            }
            const insetX = Math.min(1, (box.right - box.left) / 2);
            const insetY = Math.min(1, (box.bottom - box.top) / 2);
            const points: Array<[number, number]> = [
                [(box.left + box.right) / 2, (box.top + box.bottom) / 2],
                [box.right - insetX, box.top + insetY],
                [box.left + insetX, box.top + insetY],
                [box.right - insetX, box.bottom - insetY],
                [box.left + insetX, box.bottom - insetY],
            ];
            const point = points.find(([x, y]) => {
                const hit = document.elementFromPoint(x, y);
                if (!hit || !scroller.contains(hit)) {
                    return false;
                }
                // A descendant panel can consume the wheel before the panel
                // we need to move. Aim at an exposed part of that panel.
                for (let child: Element | null = hit; child && child !== scroller; child = child.parentElement) {
                    const childStyle = getComputedStyle(child);
                    if (
                        (deltaX !== 0 && scrolls(childStyle.overflowX) && child.scrollWidth > child.clientWidth) ||
                        (deltaY !== 0 && scrolls(childStyle.overflowY) && child.scrollHeight > child.clientHeight)
                    ) {
                        return false;
                    }
                }
                return true;
            });
            if (!point) {
                continue;
            }
            return {
                x: point[0],
                y: point[1],
                deltaX,
                deltaY,
            };
        }
    }
    return false;
}

function describeObstruction(target: Element | string | null | undefined) {
    const candidates =
        typeof target === 'string' ? Array.from(document.querySelectorAll<HTMLElement>(target)) : target ? [target as HTMLElement] : [];
    if (candidates.length === 0) {
        return 'not rendered';
    }
    const describe = (element: Element | null) => {
        if (!element) {
            return 'nothing';
        }
        const id = element.id ? `#${element.id}` : '';
        const classes =
            typeof element.className === 'string' && element.className
                ? `.${element.className.trim().split(/\s+/u).slice(0, 3).join('.')}`
                : '';
        return `<${element.tagName.toLowerCase()}${id}${classes}>`;
    };
    return candidates
        .map((candidate) => {
            if (!candidate.isConnected) {
                return 'detached';
            }
            const rect = candidate.getBoundingClientRect();
            if (rect.width <= 0 || rect.height <= 0) {
                return 'zero size';
            }
            const hit = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
            return `covered by ${describe(hit)}`;
        })
        .join('; ');
}

/** Resolves once the target has the same on-screen box on consecutive painted frames. */
function readTargetAtRest(target: Element | string | null | undefined, beforeWheel?: string) {
    return new Promise<string>((resolve) => {
        const read = () =>
            (typeof target === 'string' ? Array.from(document.querySelectorAll(target)) : target ? [target] : [])
                .filter((element) => element.isConnected)
                .map((element) => {
                    const rect = element.getBoundingClientRect();
                    return rect.width > 0 && rect.height > 0 ? `${rect.left},${rect.top},${rect.width},${rect.height}` : '';
                })
                .filter(Boolean)
                .join(';');
        requestAnimationFrame(() => {
            const first = read();
            requestAnimationFrame(() => {
                const second = read();
                requestAnimationFrame(() => resolve(first && first !== beforeWheel && first === second && second === read() ? second : ''));
            });
        });
    });
}

type TTargetProbe<TResult> = (resolved: Element | string | null | undefined, beforeWheel?: string) => TResult;

/** A found target is resolved inside the same page task as the probe; selectors and handles go in as arguments. */
function foundTargetExpression(probe: TTargetProbe<unknown>, target: IFoundTarget<unknown>, beforeWheel?: string) {
    return `(${probe.toString()})((${target.find.toString()})(${JSON.stringify(target.arg ?? null)}), ${JSON.stringify(beforeWheel ?? null)})`;
}

function waitForTargetProbe<TResult>(
    page: Page,
    target: TClickTarget,
    probe: TTargetProbe<TResult>,
    deadline: number,
    beforeWheel?: string,
) {
    const options = { timeout: Math.max(1, deadline - Date.now()) };
    return typeof target === 'string' || !('find' in target)
        ? page.waitForFunction(probe, options, target, beforeWheel)
        : page.waitForFunction(foundTargetExpression(probe, target, beforeWheel), options);
}

function evaluateTargetProbe<TResult>(page: Page, target: TClickTarget, probe: TTargetProbe<TResult>) {
    return (
        typeof target === 'string' || !('find' in target)
            ? page.evaluate(probe, target)
            : page.evaluate(foundTargetExpression(probe, target))
    ) as Promise<TResult>;
}

async function waitForPointerStep(page: Page, target: TClickTarget, deadline: number) {
    try {
        const handle = await waitForTargetProbe(page, target, findPointerStep, deadline);
        const step = (await handle.jsonValue()) as IPointerStep;
        await handle.dispose();
        return step;
    } catch (error) {
        const reason = await evaluateTargetProbe(page, target, describeObstruction).catch(() => 'page unavailable');
        throw new Error(`A person could not click ${describeTarget(target)}: ${reason}`, { cause: error });
    }
}

/**
 * Returns the viewport point a person would click for `target`, wheeling its
 * scroll container until the target is in view and nothing covers it.
 */
export async function revealForPointer(page: Page, target: TClickTarget, timeoutMs = DEFAULT_TIMEOUT_MS) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
        const step = await waitForPointerStep(page, target, deadline);
        if (step.deltaX === 0 && step.deltaY === 0) {
            // A person aims once the target stops moving: a menu that is
            // still scaling in, or a panel sliding into place, is not
            // clicked mid-animation.
            await page.mouse.move(step.x, step.y);
            await (await waitForTargetProbe(page, target, readTargetAtRest, deadline)).dispose();
            // Read geometry and hit-test together for the press, rather than
            // using a snapshot from a wait handle across more CDP round trips.
            const settled = await evaluateTargetProbe(page, target, findPointerStep);
            if (settled && settled.deltaX === 0 && settled.deltaY === 0 && settled.x === step.x && settled.y === step.y) {
                await page.mouse.move(settled.x, settled.y);
                const press = await evaluateTargetProbe(page, target, findPointerStep);
                if (press && press.deltaX === 0 && press.deltaY === 0 && press.x === settled.x && press.y === settled.y) {
                    return {
                        x: press.x,
                        y: press.y,
                    };
                }
            }
            continue;
        }
        await page.mouse.move(step.x, step.y);
        const boxHandle = await waitForTargetProbe(page, target, readTargetAtRest, deadline);
        const beforeWheel = (await boxHandle.jsonValue()) as string;
        await boxHandle.dispose();
        await page.mouse.wheel({
            deltaX: step.deltaX,
            deltaY: step.deltaY,
        });
        // Wheel acknowledgement can precede scrolling. Wait for its effect,
        // then for the target's box to stop moving before aiming again.
        try {
            await (await waitForTargetProbe(page, target, readTargetAtRest, deadline, beforeWheel)).dispose();
        } catch (error) {
            const reason = await evaluateTargetProbe(page, target, describeObstruction).catch(() => 'page unavailable');
            throw new Error(
                `A person could not scroll ${describeTarget(target)} into view: wheel did not move or settle the target; ${reason}`,
                { cause: error },
            );
        }
    }
}

/** Clicks `target` the way a person does, or fails naming what is in the way. */
export async function clickAsUser(page: Page, target: TClickTarget, options: IClickAsUserOptions = {}) {
    const point = await revealForPointer(page, target, options.timeoutMs);
    await page.mouse.click(point.x, point.y, {
        ...(options.button ? { button: options.button } : {}),
        ...(options.count ? { count: options.count } : {}),
        ...(options.delay ? { delay: options.delay } : {}),
    });
}

/**
 * Clicks the element a self-contained page function returns, as a person
 * would. Use it where a selector alone cannot name the target, such as a row
 * picked by its text. `find` must not close over Node values; pass them in `arg`.
 */
export async function clickFoundAsUser<TArg>(
    page: Page,
    find: (arg: TArg) => Element | null | undefined,
    arg: TArg,
    options: IClickAsUserOptions & { description: string },
) {
    await clickAsUser(
        page,
        {
            find: find as IFoundTarget<unknown>['find'],
            arg,
            description: options.description,
        },
        options,
    );
}

/**
 * A menu accelerator as a person presses it: the main process runs the
 * application-menu item with this id or accelerator, honouring its enabled
 * and visible state, against the window the key would reach. Page key events
 * never reach the native menu on macOS. Fails when the item cannot run.
 * Returns before the item runs, so an item that closes the window still
 * reports; wait for its effect as after a key press.
 */
export async function activateMenuItemAsUser(page: Page, query: TApplicationMenuItemQuery) {
    const result = await activateElectronMenuItem(page, query);
    if (!result.activated) {
        throw new Error(`Menu item ${JSON.stringify(query)} did not run: ${result.reason}`);
    }
    return result;
}
