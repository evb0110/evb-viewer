"""W16 with real input: drag tabs onto a pane edge, across panes, and the shown PDF onto its own
pane's edge."""
import time
from c2lane import App, strip, check

with App(['Alpha.pdf', 'Beta.pdf', 'Gamma.pdf'], label='drag') as app:
    g = app.geometry()
    labels = [c for c in strip(app.snap('start'), 8, 56) if c[2] > 30]
    print('labels', labels, flush=True)
    beta = labels[1]
    # Beta (not shown) onto the right edge of its own pane's content.
    app.drag((beta[0], beta[1]), (g['WIDTH'] - 60, g['HEIGHT'] // 2), settle=1.5)
    moves = [r for r in app.rows() if r.get('event') == 'tab-moved']
    print('moved', moves[-1:], flush=True)
    check(len(moves) == 1 and len(moves[-1]['panes']) == 2 and len(moves[-1]['panes'][1]) == 1,
          'Beta dropped on the right edge moved into a new pane')
    check(app.name() == 'Beta.pdf', 'the moved tab is in front')
    app.snap('after-edge')
    # Gamma (left pane) onto Beta's tab in the right pane: it goes before Beta.
    left = [c for c in strip(app.snap('two-panes'), 8, 56) if 30 < c[2] < 400]
    print('labels', left, flush=True)
    gamma, beta = left[1], left[2]
    app.drag((gamma[0], gamma[1]), (beta[0] - beta[2] // 4, beta[1]), settle=1.5)
    moves = [r for r in app.rows() if r.get('event') == 'tab-moved']
    print('moved', moves[-1:], flush=True)
    check(len(moves) == 2 and [len(p) for p in moves[-1]['panes']] == [1, 2], 'Gamma joined the other pane')
    check(moves[-1]['panes'][1][0] == moves[-1]['tab'], 'Gamma went before Beta')
    app.snap('across')
    # Gamma is shown and a linkable PDF: onto its own pane's bottom edge it opens a second view.
    tabs = [c for c in strip(app.snap('before-view'), 8, 56) if 30 < c[2] < 400]
    print('labels', tabs, flush=True)
    gamma = tabs[1]
    app.drag((gamma[0], gamma[1]), (g['WIDTH'] * 3 // 4, g['HEIGHT'] - 50), settle=2)
    splits = [r for r in app.rows() if r.get('event') == 'split']
    print('split', splits[-1:], flush=True)
    check(bool(splits) and splits[-1].get('linked') is True, 'the shown PDF on its own edge opened a linked view')
    check(app.name() == 'Gamma.pdf', 'the new view of Gamma is in front')
    app.snap('linked-view')
