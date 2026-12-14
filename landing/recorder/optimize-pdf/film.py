"""Full desktop frames. The file-size and zoom details stay tied to the same comparison dialog."""
import json
from pathlib import Path

root = Path('.devkit/optimize-pdf')
actions = json.loads((root / 'actions.json').read_text())


def shot(name, seconds, **extra):
    assert (root / f'{name}.png').is_file()
    return dict(file=f'{name}.png', seconds=seconds, **extra)


def click(name, seconds, detail):
    return shot(name, seconds, focus=actions[name], detail=detail)


steps = [
    dict(id='menu', shots=[
        shot('opened', 2.2), click('menu', 2.5, [0, 0, 237, 100]),
        shot('choose', 1), click('choose', 3, [13, 192, 291, 112])
    ]),
    dict(id='balance', shots=[
        shot('preset', 1.7), shot('preset', 3, detail=[225, 405, 244, 33], focus=[240, 417, 167, 17], pointer=[423, 423]),
        click('run', 2.6, [674, 643, 263, 92])
    ]),
    dict(id='compare', shots=[
        shot('compare', 1.5), shot('compare', 3.2, detail=[211, 175, 294, 91]),
        click('zoom', 2.8, [642, 378, 302, 69]),
        shot('zoomed', 1.1), shot('zoomed', 2.2, detail=[275, 607, 266, 131], focus=[283, 613, 251, 114], click=False),
        shot('zoomed', 2.2, detail=[613, 607, 266, 131], focus=[621, 613, 251, 114], click=False)
    ]),
    dict(id='save', shots=[
        click('save', 3, [619, 762, 317, 75]),
        shot('saved', 3.5, detail=[744, 750, 407, 109])
    ])
]
data = dict(slug='optimize-pdf', view='computer', lang='en', width=1152, height=860, steps=steps)
(root / 'optimize-pdf.json').write_text(json.dumps(data, indent=2) + '\n')
