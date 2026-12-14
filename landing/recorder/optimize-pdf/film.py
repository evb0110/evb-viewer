# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Crop around genuine controls. Leave the bottom quarter empty for native captions."""
import json
import subprocess
from functools import cache
from pathlib import Path
from PIL import Image, ImageDraw

work = Path(".devkit/optimize-pdf")
public = Path("landing/public/films/optimize-pdf")
public.mkdir(exist_ok=True)
boxes = {a['name']: a for a in json.loads((work/'actions.json').read_text())}
fps = 20
W, H = 1088, 816
timeline = [
    (0, "menu", (0, 0, 360, 260), 695),
    (2, "choose", (0, 43, 346, 297), 642),
    (5, "preset", (279, 302, 588, 326), 908),
    (9, "run", (625, 516, 410, 245), 690),
    (12, "save", (277, 168, 478, 126), 697),
    (14.5, "save", (276, 385, 730, 397), 945),
    (18, "save", (610, 603, 416, 280), 660),
]

@cache
def frame(i):
    start, name, (x,y,w,h), width = timeline[i]
    scale = width / w
    height = round(h*scale)
    crop = Image.open(work/(name+".png")).crop((2*x,2*y,2*(x+w),2*(y+h))).resize((width,height),Image.Resampling.LANCZOS)
    canvas = Image.new("RGB",(W,H),"#113948")
    if width < 800:
        paper = Image.open(work/("original.png" if start < 12 else "copy.png")).convert("RGBA").resize((352,469), Image.Resampling.LANCZOS)
        canvas.paste(paper, (714,64),paper)
    draw = ImageDraw.Draw(canvas)
    l = (W-width)//2 if width > 800 else (752-width)//2
    t = (575-height)//2
    draw.rounded_rectangle((l-6,t-6,l+width+6,t+height+6),radius=8,fill="#edf0ed")
    canvas.paste(crop,(l,t))
    if start == 12 or start == 14.5:
        return canvas, None
    box = boxes[name]
    a,b = round(l+(box["x"]-x)*scale), round(t+(box["y"]-y)*scale)
    c = a+round((267 if name == "preset" else box["width"])*scale)
    d = b+round(box['height']*scale)
    pad = 10 if name=="preset" else 5
    draw.rounded_rectangle((a-pad,b-pad,c+pad,d+pad),radius=10,width=5,outline="#b04300")
    return canvas, (round(a+(c-a)*.73),d-2)

def shot(s):
    i = max(k for k,step in enumerate(timeline) if s >= step[0])
    layer, point = frame(i)
    if not point:
        return layer
    x,y = point
    end = timeline[i+1][0] if i+1 < len(timeline) else 21
    k = 1-min(1,(s-timeline[i][0])/.50)
    x += round(60*k*k)
    y += round(39*k*k)
    size = 38 - round(10*max(0,1-abs(s-end+.28)/.22))
    canvas = layer.copy()
    draw = ImageDraw.Draw(canvas)
    path = [(x+round(dx*size), y+round(dy*size)) for dx,dy in
            [(0,0),(.84,.55),(.5,.64),(.77,1.04),(.54,1.19),(.28,.79),(.03,1.04),(0,0)]]
    draw.polygon(path,fill="#ffb13e")
    draw.line(path, fill="#442610", width=3, joint="curve")
    return canvas

shot(3).resize((640,480),Image.Resampling.LANCZOS).save(public/"demo.webp",quality=85)
proof = Image.new("RGB",(4*408,2*306))
for i,(s,*_) in enumerate(timeline):
    proof.paste(shot(s+1).resize((408,306)), (408*(i%4),306*(i//4)))
proof.save(work/"proof.jpg", quality=94)
with subprocess.Popen([
    "ffmpeg","-loglevel","error","-y","-f","rawvideo","-pix_fmt","rgb24",
    "-s",f"{W}x{H}","-r",str(fps),"-i","-","-an","-c:v","libx264",
    "-crf","21","-threads","3","-pix_fmt","yuv420p","-movflags","+faststart",str(public/"demo.mp4")
],stdin=subprocess.PIPE) as encoder:
    for n in range(fps*21):
        encoder.stdin.write(shot(n/fps).tobytes())
if encoder.returncode:
    raise SystemExit(encoder.returncode)
