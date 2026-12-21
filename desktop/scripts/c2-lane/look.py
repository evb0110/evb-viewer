"""Capture the window with its surroundings: OUT/look-<name>.png. SETTINGS env writes settings.json."""
import json, os, time
from pathlib import Path
from c2lane import App

settings = json.loads(os.environ.get('SETTINGS', '{}'))
app = App(['Alpha.pdf', 'Beta.pdf', 'Gamma.pdf'], label='look-' + os.environ.get('NAME', 'x'))
profile = app.work / 'config' / 'EVB Viewer Next'
profile.mkdir(parents=True, exist_ok=True)
(profile / 'settings.json').write_text(json.dumps({'version': 2, **settings}))
with app:
    time.sleep(1)
    print('geometry', app.geometry(), 'name', app.name(), flush=True)
    app.snap('window', frame=60)
