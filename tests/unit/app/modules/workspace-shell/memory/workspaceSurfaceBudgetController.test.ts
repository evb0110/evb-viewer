import { describe, expect, it } from 'vitest';
import { createWorkspaceSurfaceBudgetController } from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
describe('workspace surface budget controller', () => {
    it('accounts surface leases by category and scope and releases idempotently', () => {
        const controller = createWorkspaceSurfaceBudgetController(1_000);
        const first = controller.reserve({
            scopeId: 'viewer-a',
            category: 'pdf-page-canvas',
            bytes: 400,
        });
        controller.reserve({
            scopeId: 'viewer-b',
            category: 'pdf-thumbnail-canvas',
            bytes: 150,
        });

        expect(controller.getSnapshot()).toMatchObject({
            maxBytes: 1_000,
            reservedBytes: 550,
            leaseCount: 2,
            reservedBytesByCategory: {
                'pdf-page-canvas': 400,
                'pdf-thumbnail-canvas': 150,
            },
        });

        first.release();
        first.release();
        controller.releaseScope('viewer-b');
        expect(controller.getSnapshot()).toMatchObject({
            reservedBytes: 0,
            leaseCount: 0,
        });
    });
    it('rejects a provisional reservation when protected surfaces exhaust the budget', () => {
        const controller = createWorkspaceSurfaceBudgetController(1_000);
        controller.reserve({
            scopeId: 'visible',
            category: 'pdf-page-canvas',
            bytes: 800,
            canEvict: () => false,
        });

        const rejected = controller.tryReserve({
            scopeId: 'pending',
            category: 'pdf-page-canvas',
            bytes: 300,
            canEvict: () => false,
        });

        expect(rejected).toBeNull();
        expect(controller.getSnapshot()).toMatchObject({
            reservedBytes: 800,
            leaseCount: 1,
        });
    });

    it('does not evict live surfaces when a provisional reservation cannot fit', () => {
        const controller = createWorkspaceSurfaceBudgetController(1_000);
        const evicted: string[] = [];
        controller.reserve({
            scopeId: 'thumbnail',
            category: 'pdf-thumbnail-canvas',
            bytes: 400,
            evict: () => evicted.push('thumbnail'),
        });

        const rejected = controller.tryReserve({
            scopeId: 'oversized',
            category: 'pdf-page-canvas',
            bytes: 1_200,
            canEvict: () => false,
        });

        expect(rejected).toBeNull();
        expect(evicted).toEqual([]);
        expect(controller.getSnapshot()).toMatchObject({
            reservedBytes: 400,
            leaseCount: 1,
        });
    });
    it('evicts low-priority reclaimable surfaces as the live pressure budget contracts', () => {
        const controller = createWorkspaceSurfaceBudgetController(1_000);
        const evicted: string[] = [];
        controller.reserve({
            scopeId: 'thumb',
            category: 'pdf-thumbnail-canvas',
            bytes: 300,
            priority: 0,
            evict: () => evicted.push('thumb'),
        });
        controller.reserve({
            scopeId: 'visible',
            category: 'pdf-page-canvas',
            bytes: 300,
            priority: 100,
            evict: () => evicted.push('visible'),
            canEvict: () => false,
        });

        controller.setPressureLevel('critical');

        expect(evicted).toEqual(['thumb']);
        expect(controller.getSnapshot()).toMatchObject({
            effectiveMaxBytes: 500,
            pressureLevel: 'critical',
            reservedBytes: 300,
        });
    });
    it('resizes an owned lease without losing accounting or reviving released resources', () => {
        const budget = createWorkspaceSurfaceBudgetController(1_000);
        const current = budget.reserve({
            scopeId: 'current',
            category: 'pdf-page-canvas',
            bytes: 400,
            canEvict: () => false,
        });
        const pending = budget.reserve({
            scopeId: 'pending',
            category: 'pdf-page-canvas',
            bytes: 200,
            canEvict: () => false,
        });
        // A required lease is refused only for what it alone would hold.
        expect(pending.resize(1_100)).toBe(false);
        expect(pending.bytes).toBe(200);
        expect(budget.getSnapshot().reservedBytes).toBe(600);
        expect(pending.resize(700)).toBe(true);
        expect(pending.bytes).toBe(700);
        expect(budget.getSnapshot().reservedBytes).toBe(1_100);
        expect(pending.resize(100)).toBe(true);
        pending.release();
        expect(pending.resize(300)).toBe(false);
        current.release();
        expect(budget.getSnapshot()).toMatchObject({
            reservedBytes: 0,
            leaseCount: 0,
        });
    });
});
