#!/usr/bin/env python3
"""Measures how long previews hold up the visible page in `evb-engine view`.

usage: measure-preview-contention.py ENGINE [--slice JSON] [--repeats N]

Writes synthetic heavy PDFs, then asks for K previews and, right after them, for
the tiles of a page nobody has read yet. "shared" sends both to one process, as
one reader does. "split" sends the previews to a second process. Linux only for
the memory figures (/proc).
"""
import argparse, json, os, random, statistics, subprocess, tempfile, threading, time, zlib
from pathlib import Path

W, H = 612, 792


def pdf(path, contents, images):
    """One content stream per page, and optionally one image XObject per page."""
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", None]
    kids = []
    for index, content in enumerate(contents):
        page = len(objects) + 1
        kids.append(page)
        image = images[index] if images else None
        resources = b"<< /XObject << /I %d 0 R >> >>" % (page + 2) if image else b"<< >>"
        objects.append(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 %d %d] /Resources %s /Contents %d 0 R >>"
            % (W, H, resources, page + 1)
        )
        data = zlib.compress(content, 1)
        objects.append(b"<< /Length %d /Filter /FlateDecode >>\nstream\n" % len(data) + data + b"\nendstream")
        if image:
            w, h, data = image
            objects.append(
                b"<< /Type /XObject /Subtype /Image /Width %d /Height %d /ColorSpace /DeviceRGB"
                b" /BitsPerComponent 8 /Filter /FlateDecode /Length %d >>\nstream\n" % (w, h, len(data))
                + data + b"\nendstream"
            )
    objects[1] = b"<< /Type /Pages /Count %d /Kids [%s] >>" % (len(kids), b" ".join(b"%d 0 R" % k for k in kids))
    out, offsets = bytearray(b"%PDF-1.7\n"), []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % number + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % at for at in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    path.write_bytes(out)


def scan(path, pages, dpi=300):
    w, h = W * dpi // 72, H * dpi // 72
    rng = random.Random(1)
    images = []
    for _ in range(pages):
        grain = [bytes(rng.choices(range(200, 256), k=w * 3)) for _ in range(48)]
        images.append((w, h, zlib.compress(b"".join(grain[rng.randrange(48)] for _ in range(h)), 1)))
    pdf(path, [b"q %d 0 0 %d 0 0 cm /I Do Q" % (W, H)] * pages, images)


def drawing(path, pages, curves=40000):
    contents = []
    for seed in range(pages):
        rng = random.Random(seed)
        parts = [b"0.3 w"]
        for _ in range(curves):
            x, y = rng.uniform(0, W), rng.uniform(0, H)
            parts.append(b"%.2f %.2f m %.2f %.2f %.2f %.2f %.2f %.2f c S" % (
                x, y, *(v for _ in range(3) for v in (x + rng.uniform(-40, 40), y + rng.uniform(-40, 40)))))
        contents.append(b"\n".join(parts))
    pdf(path, contents, None)


class View:
    def __init__(self, engine, path, memory_mb):
        self.process = subprocess.Popen([engine, "view"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.arrived, self.failed, self.ready = {}, [], threading.Condition()
        threading.Thread(target=self.read, daemon=True).start()
        self.send({"open": {"path": str(path), "revision": "bench", "memoryMb": memory_mb, "components": []}})
        self.wait(["opened"])

    def read(self):
        out = self.process.stdout
        while line := out.readline():
            header = json.loads(line)
            out.read(header["bytes"])
            with self.ready:
                if header["type"] == "error":
                    self.failed.append(header)
                self.arrived[header.get("generation", header["type"])] = time.perf_counter()
                self.ready.notify_all()

    def send(self, request):
        self.process.stdin.write(json.dumps(request).encode() + b"\n")
        self.process.stdin.flush()

    def wait(self, keys):
        with self.ready:
            assert self.ready.wait_for(lambda: self.failed or all(k in self.arrived for k in keys), 60), "no answer"
            assert not self.failed, self.failed
            return max(self.arrived[k] for k in keys)

    def render(self, generation, page, scale, rect, preview, view, slice_):
        x, y, w, h = rect
        self.send({"render": {
            "generation": generation, "page": page, "matrix": [scale, 0, 0, -scale, -x, H * scale - y],
            "width": w, "height": h, "opaque": True, "preview": preview, "view": view, "slice": slice_}})

    def memory(self):
        """Proportional resident MiB now and the peak resident MiB."""
        try:
            read = lambda name, key: next(
                int(l.split()[1]) / 1024 for l in open(f"/proc/{self.process.pid}/{name}") if l.startswith(key))
            return read("smaps_rollup", "Pss:"), read("status", "VmHWM:")
        except OSError:
            return 0.0, 0.0

    def close(self):
        self.send("close")
        self.process.wait(10)


def visible(view, generation, page, slice_, scale=2.0, height=1400):
    """The tiles of one screen of `page`, two at a time as the viewer asks."""
    width = int(W * scale)
    tiles = [(x, y, min(512, width - x), min(512, height - y))
             for y in range(0, height, 512) for x in range(0, width, 512)]
    began, last = time.perf_counter(), None
    for index, rect in enumerate(tiles):
        if index >= 2:
            view.wait([generation + index - 2])
        rest = tiles[index:]
        left, top = min(t[0] for t in rest) - rect[0], min(t[1] for t in rest) - rect[1]
        right = max(t[0] + t[2] for t in rest) - rect[0]
        bottom = max(t[1] + t[3] for t in rest) - rect[1]
        view.render(generation + index, page, scale, rect, False, [left, top, right - left, bottom - top], slice_)
    last = view.wait([generation + i for i in range(len(tiles))])
    return (last - began) * 1000


def run(engine, path, pages, previews, split, memory_mb, repeats, slice_):
    times, memory = [], []
    for repeat in range(repeats):
        page_view = View(engine, path, memory_mb)
        rail = View(engine, path, memory_mb) if split else page_view
        # A page is on screen already.
        visible(page_view, 1000, 1, slice_)
        size = (128, round(128 * H / W))
        first = 2 + (repeat * 3) % max(1, pages - previews - 2)
        for index in range(previews):
            rail.render(2000 + index, first + index, 128 / W, (0, 0, *size), True, None, slice_)
        times.append(visible(page_view, 3000, pages, slice_))
        if previews:
            rail.wait([2000 + i for i in range(previews)])
        views = {id(v): v for v in (page_view, rail)}.values()
        memory.append(tuple(map(sum, zip(*(v.memory() for v in views)))))
        for v in views:
            v.close()
    return times, memory


def main():
    args = argparse.ArgumentParser()
    args.add_argument("engine")
    args.add_argument("--slice", default='{"intent": "display"}')
    args.add_argument("--repeats", type=int, default=5)
    args.add_argument("--memory-mb", type=int, default=8192)
    args = args.parse_args()
    slice_, pages = json.loads(args.slice), 8
    with tempfile.TemporaryDirectory() as scratch:
        print(f"{'pages':8} {'process':7} previews  median ms  slowest ms  Pss MiB  peak MiB")
        for name, make in (("scan", scan), ("drawing", drawing)):
            path = Path(scratch) / f"{name}.pdf"
            make(path, pages)
            for previews, split in ((0, False), (1, False), (2, False), (4, False), (1, True), (4, True)):
                times, memory = run(args.engine, path, pages, previews, split, args.memory_mb, args.repeats, slice_)
                pss, peak = (statistics.median(column) for column in zip(*memory))
                print(f"{name:8} {'split' if split else 'shared':7} {previews:8}  {statistics.median(times):9.0f}"
                      f"  {max(times):10.0f}  {pss:7.0f}  {peak:8.0f}", flush=True)


if __name__ == "__main__":
    main()
