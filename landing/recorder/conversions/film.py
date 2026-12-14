# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.2.0"]
# ///
"""Reframe the real desktop controls and pair them with physical Atlas sheets."""
from functools import cache
from pathlib import Path
import subprocess
import sys
from PIL import Image, ImageChops, ImageDraw, ImageStat

work = Path(".devkit/conversions")
sheets = Path(".devkit/extract-pages")
fps = 20
W,H = 960,720
# CSS pixels at the recorded viewport. Native controls/captions use the lower quarter.
start=((944,90,366,204),(1137,153,125,33))
save=((0,0,416,219),(163,7,31,39))
saveas=((0,0,416,219),(170,99,210,32))
last=((0,0,1320,900),None)
scenes={
 'copy-region': ('native',1,[
  (0,'more',(596,0,304,160),(852,10,36,35)),
  (3,'tool',(594,88,300,226),(637,229,230,36)),
  (6,'start',(271,125,561,450),None),(8,'drag',(271,125,561,450),None),
  (11,'accept',(275,96,533,439),(349,109,137,32)),
  (15,'result',(0,0,646,672),None)]),
 'images-to-pdf': ('images',3,[
  (0,'combine',(0,96,336,205),(48,203,240,39)),
  (3,'choose',(586,202,429,262),(729,372,133,39)),
  (6,'order',(310,205,382,221),None),
  (8,'order',(1030,690,273,175),(1108,778,151,35)),
  (11,'save',*save),(13,'saveas',*saveas),(16,'last',*last)]),
 'djvu-to-pdf': ('djvu',2,[
  (0,'open',*start),
  (3,'convert',(385,36,549,276),(754,104,125,27)),
  (7,'dialog',(426,398,470,125),(440,407,437,109)),
  (10,'dialog',(633,653,270,136),(778,727,99,32)),
  (12,'save',*save),(14,'saveas',*saveas),(16,'last',*last)]),
 'repair-pdf': ('repair',1,[
  (0,'open',*start),(4,'menu',(0,0,646,294),None),
  (7,'menu',(0,0,341,164),(10,9,77,36)),
  (10,'files',(0,47,310,256),(23,196,265,35)),
  (14,'reopen',(0,0,646,294),None),(17,'last',*last)])
}

@cache
def art(n):
    return Image.open(work/f'art{n}.png').convert('RGBA')

@cache
def shot(file,box):
    x,y,w,h=box
    k=min(612/w,462/h)
    with Image.open(work/file) as im:
        if file=='native-result.png':
            assert im.size==(646,672),file
            return im.resize((round(w*k),round(h*k)),Image.Resampling.LANCZOS),k
        if file.startswith('native-'):
            # Exclude the local status bar and document path from every frame.
            assert im.size==(1800,1336) and y+h<=620,file
            dpr=2
        else:
            assert im.size==(1980,1350),file
            dpr=1.5
        crop=im.crop(tuple(round(t*dpr) for t in (x,y,x+w,y+h)))
        return crop.resize((round(w*k),round(h*k)),Image.Resampling.LANCZOS),k

def ease(t):
    t=max(0,min(1,t))
    return t*t*(3-2*t)

def board(slug,t):
    key,count,parts=scenes[slug]
    idx=max(i for i,r in enumerate(parts) if r[0]<=t)
    start_at,file,box,mark=parts[idx]
    next_at=parts[idx+1][0] if idx+1<len(parts) else 20
    pic,k=shot(key+'-'+file+'.png',box)
    frame=Image.new('RGB',(W,H),'#113647')
    d=ImageDraw.Draw(frame)
    x,y=338-pic.width//2,269-pic.height//2
    d.rounded_rectangle((x-6,y-6,x+pic.width+6,y+pic.height+6),8,fill='#f7f5ed')
    frame.paste(pic,(x,y))
    dragging=key=='native' and file=='start'
    if dragging:
        q=ease((t-start_at)/1.85)
        mark=(409,183,323*q,336*q)
    if mark:
        a,b,w,h=mark
        l,r=x+round(k*(a-box[0])),x+round(k*(a+w-box[0]))
        top,bot=y+round(k*(b-box[1])),y+round(k*(b+h-box[1]))
        d.rounded_rectangle((l-3,top-3,r+3,bot+3),9,outline='#c14b13',width=4)
        q=1-ease((t-start_at)*2)
        px,py=int(l+(r-l)*.73+q*32),int(bot-4+q*27)
        if dragging:
            px,py=r,bot
        scale=1-.25*ease((t-next_at+.3)*5)
        path=[(px+round(a*scale),py+round(b*scale)) for a,b in ((0,0),(32,19),(19,23),(28,37),(20,41),(11,26),(1,36),(0,0))]
        d.polygon(path,fill='#ffc463')
        d.line(path,fill='#442711',width=3,joint='curve')
    q=ease((t-15.25)/.75)
    for i in range(count):
        paper=art(6 if key=="repair" and t>=17 else i+1)
        size=round(288-33*q)
        layer=paper.resize((size,round(size*paper.height/paper.width)),Image.Resampling.BILINEAR)
        y=269+round((i-(count-1)/2)*(157-57*q))
        frame.paste(layer,(808-size//2,y-layer.height//2),layer)
    return frame

def render(slug):
    out=Path('landing/public/films')/slug
    out.mkdir(exist_ok=True,parents=True)
    poster={'copy-region':9,'images-to-pdf':6.5,'djvu-to-pdf':4,'repair-pdf':11}[slug]
    board(slug,poster).save(out/'demo.webp',quality=88)
    cmd=['ffmpeg','-loglevel','error','-y','-f','rawvideo','-pix_fmt','rgb24','-s','960x720','-r',str(fps),'-i','-','-c:v','libx264','-threads','2','-preset','fast','-crf','20','-pix_fmt','yuv420p','-movflags','+faststart','-an',str(out/'demo.mp4')]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE) as proc:
        with proc.stdin:
            for i in range(20*fps):
                proc.stdin.write(board(slug,i/fps).tobytes())
        if proc.wait():
            raise RuntimeError(slug)

# Compare every output page in order to the synthetic input, including both TIFF frames.
for slug in sys.argv[1:] or scenes:
    key,count,_=scenes[slug]
    if key=='native':
        expected=Image.open(work/'native-start.png').convert('RGB').crop((818,366,1464,1038))
        actual=Image.open(work/'native-result.png').convert('RGB')
        delta=ImageStat.Stat(ImageChops.difference(expected,actual)).mean
        print(slug,actual.size,delta,flush=True)
        assert actual.size==expected.size and max(delta)<9 and min(ImageStat.Stat(actual).stddev)>20
        render(slug)
        continue
    for i in range(1,(6 if key=='repair' else count)+1):
        source=Image.open(sheets/f'page-{i}.ppm').convert('RGB')
        rendered=Image.open(work/f'{key}-{i}.ppm').resize(source.size)
        delta=ImageStat.Stat(ImageChops.difference(rendered,source)).mean
        print(slug,i,delta,flush=True)
        assert max(delta)<9
    render(slug)
