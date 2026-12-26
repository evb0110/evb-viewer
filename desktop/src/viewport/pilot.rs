//! M07. One explicitly requested harness child, inherited pipes only.
//! Time the canvas paint itself. Neither tile completion nor the next GPUI
//! callback is evidence that the compositor displayed a frame.
use super::{Status, TileKey, Viewer, Zoom, tiles};
use futures::{SinkExt, StreamExt, channel::mpsc, executor::block_on};
use gpui::{
    App, Bounds, Context, Modifiers, Pixels, PlatformInput, ScrollDelta, ScrollEvent, Window,
    point, px,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io::{self, BufRead, Read, Write},
    sync::{Mutex, mpsc::SyncSender},
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Linux: what wgpu selected. Windows and macOS have one renderer each.
static BACKEND: Mutex<Option<&str>> = Mutex::new(if cfg!(windows) {
    Some("direct3d11")
} else if cfg!(target_os = "macos") {
    Some("metal")
} else {
    None
});

struct GraphicsLog;

impl log::Log for GraphicsLog {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.target().starts_with("gpui_renderer_wgpu") && meta.level() == log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            // The pinned renderer logs this only after selecting the device.
            if message.starts_with("Selected GPU adapter: ") {
                *BACKEND.lock().unwrap() = match message.rsplit_once(' ') {
                    Some((_, "(Vulkan)")) => Some("vulkan"),
                    Some((_, "(Gl)")) => Some("gl"),
                    _ => None,
                };
            }
        }
    }
    fn flush(&self) {}
}

#[cfg(unix)]
fn inherited_pipes() -> bool {
    use std::os::unix::fs::FileTypeExt;
    [0, 1].iter().all(|fd| {
        std::fs::metadata(format!("/dev/fd/{fd}")).is_ok_and(|meta| {
            let kind = meta.file_type();
            kind.is_fifo() || kind.is_socket()
        })
    })
}

#[cfg(windows)]
fn inherited_pipes() -> bool {
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
        System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
    };
    [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE]
        .iter()
        // SAFETY: GetStdHandle returns a handle owned by the process or null;
        // GetFileType only queries it.
        .all(|&which| unsafe { GetFileType(GetStdHandle(which)) == FILE_TYPE_PIPE })
}

pub(crate) fn enable() {
    if !inherited_pipes() || log::set_logger(&GraphicsLog).is_err() {
        std::process::exit(2);
    }
    log::set_max_level(log::LevelFilter::Info);
}

/// The device GPUI's Metal renderer picks: not removable, low power first.
/// The macOS window reports no GPU specs at the pin.
#[cfg(target_os = "macos")]
fn metal_device() -> Option<String> {
    use objc2_metal::{MTLCopyAllDevices, MTLDevice};
    MTLCopyAllDevices()
        .iter()
        .min_by_key(|device| (device.isRemovable(), !device.isLowPower()))
        .map(|device| device.name().to_string())
}

/// Name, and whether it is a software rasterizer. GPUI reports Windows'
/// WARP adapter, the Microsoft Basic Render Driver, as hardware (M03).
fn adapter(window: &Window) -> (Option<String>, Option<bool>) {
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        (metal_device(), Some(false))
    }
    #[cfg(not(target_os = "macos"))]
    match window.gpu_specs() {
        Some(gpu) => {
            let warp = cfg!(windows) && gpu.device_name.contains("Microsoft Basic Render Driver");
            (
                Some(gpu.device_name),
                Some(gpu.is_software_emulated || warp),
            )
        }
        None => (None, None),
    }
}

fn display_server(cx: &App) -> String {
    if cfg!(windows) {
        "windows".into()
    } else if cfg!(target_os = "macos") {
        "macos".into()
    } else {
        cx.compositor_name().to_ascii_lowercase()
    }
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase", deny_unknown_fields)]
enum Command {
    Clock,
    Wheel {
        dx: f32,
        dy: f32,
        zoom: bool,
        x: f32,
        y: f32,
    },
    Zoom {
        factor: f64,
    },
    FitWidth,
    Jump {
        page: usize,
    },
    Close,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: u32,
    input: Command,
}

fn read_request(reader: &mut impl BufRead, id: u32) -> Option<Command> {
    let mut line = Vec::new();
    reader.take(1024).read_until(b'\n', &mut line).ok()?;
    if line.last() != Some(&b'\n') {
        return None;
    }
    let request: Request = serde_json::from_slice(&line).ok()?;
    if request.id != id {
        return None;
    }
    match request.input {
        Command::Wheel { dx, dy, x, y, .. }
            if dx.abs() > 120.
                || dy.abs() > 120.
                || !(0.0..1.0).contains(&x)
                || !(0.0..1.0).contains(&y) =>
        {
            None
        }
        Command::Zoom { factor }
            if !(crate::layout::ZOOM_MIN..=crate::layout::ZOOM_MAX).contains(&factor) =>
        {
            None
        }
        Command::Jump { page: 0 } => None,
        input => Some(input),
    }
}

pub(super) struct Pilot {
    start: Instant,
    epoch: f64,
    output: SyncSender<Value>,
    input: u32,
    first_page: Cell<bool>,
    wheel: Option<Value>,
}

impl Pilot {
    pub(super) fn start(window: &Window, cx: &Context<Viewer>) -> Self {
        let (mut tx, mut rx) = mpsc::channel(1);
        thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            for id in 1..=512 {
                let Some(input) = read_request(&mut stdin, id) else {
                    break;
                };
                if block_on(tx.send((id, input))).is_err() {
                    break;
                }
            }
        });
        let (output, events) = std::sync::mpsc::sync_channel(64);
        thread::spawn(move || {
            let mut stdout = io::stdout().lock();
            for event in events {
                if writeln!(stdout, "{event}")
                    .and_then(|_| stdout.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        cx.spawn_in(window, async move |weak, cx| {
            while let Some((id, input)) = rx.next().await {
                if matches!(input, Command::Close) {
                    break;
                }
                let result = cx.update(|window, cx| {
                    let Some(view) = weak.upgrade() else {
                        return false;
                    };
                    if let Command::Wheel { dx, dy, x, y, zoom } = input {
                        // Go through GPUI hit testing and the actual scroll listener.
                        let viewer = view.read(cx);
                        let position = point(
                            px(viewer.origin.0 + x * viewer.viewport.0 as f32),
                            px(viewer.origin.1 + y * viewer.viewport.1 as f32),
                        );
                        window.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position,
                                delta: ScrollDelta::Pixels(point(px(-dx), px(-dy))),
                                // The platform's zoom modifier, as M01 drove Electron.
                                modifiers: Modifiers {
                                    control: zoom && !cfg!(target_os = "macos"),
                                    platform: zoom && cfg!(target_os = "macos"),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                            cx,
                        );
                    }
                    view.update(cx, |viewer, cx| viewer.apply_pilot(id, input, cx))
                });
                if !matches!(result, Ok(true)) {
                    break;
                }
            }
            let _ = cx.update(|_, cx| cx.quit());
        })
        .detach();
        Self {
            start: Instant::now(),
            epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs_f64()
                * 1000.,
            output,
            input: 0,
            first_page: Cell::new(false),
            wheel: None,
        }
    }

    fn now(&self) -> f64 {
        self.epoch + self.start.elapsed().as_secs_f64() * 1000.
    }

    fn send(&self, event: Value) {
        // Never block painting on a stalled harness, or drop a bad frame silently.
        if self.output.try_send(event).is_err() {
            std::process::exit(74);
        }
    }

    pub(super) fn observe_wheel(
        &mut self,
        event: &ScrollEvent,
        origin: (f32, f32),
        viewport: (f64, f64),
    ) {
        let delta = super::wheel::pixel_delta(event.delta);
        self.wheel = Some(json!({
            "dx": -f32::from(delta.x), "dy": -f32::from(delta.y),
            "x": (f32::from(event.position.x) - origin.0) / viewport.0 as f32,
            "y": (f32::from(event.position.y) - origin.1) / viewport.1 as f32,
            "zoom": super::wheel::intent(event.modifiers, cfg!(target_os = "macos")).zooms(),
        }));
    }
}

impl Viewer {
    fn apply_pilot(&mut self, id: u32, input: Command, cx: &mut Context<Self>) -> bool {
        match input {
            Command::Clock | Command::Wheel { .. } => {}
            Command::Zoom { factor } => self.zoom_to(Zoom::Manual(factor), self.centre()),
            Command::FitWidth => self.zoom_to(Zoom::FitWidth, self.centre()),
            Command::Jump { page } if page <= self.pages().len() => self.jump(page),
            Command::Jump { .. } | Command::Close => return false,
        }
        let pilot = self.pilot.as_mut().unwrap();
        if !matches!(input, Command::Clock) {
            pilot.input = id;
            cx.notify();
        }
        let wheel = pilot.wheel.take();
        pilot.send(json!({"event":"ack","id":id,"at":pilot.now(),"wheel":wheel}));
        true
    }

    pub(super) fn observe_paint(
        &self,
        keys: &[TileKey],
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &App,
    ) {
        let pilot = self.pilot.as_ref().unwrap();
        let at = pilot.now();
        let sf = window.scale_factor();
        let device = |value: Pixels| (f32::from(value) * sf).round() as i64;
        let (x, y) = (device(bounds.origin.x), device(bounds.origin.y));
        let (w, h) = (device(bounds.size.width), device(bounds.size.height));
        let mut pages = Vec::new();
        let mut first = false;
        if let Some(geometry) = &self.geometry {
            for page in self.place(geometry, sf) {
                let (left, top) = page.origin;
                let (width, height) = page.raster;
                let visible = [-left, -top, w - left, h - top];
                let overlap = (top + i64::from(height)).min(h) - top.max(0);
                let across = (left + i64::from(width)).min(w) - left.max(0);
                // M01 ignores intersections narrower than eight logical pixels.
                if (overlap.min(across) as f32) < 8. * sf {
                    continue;
                }
                let grid = tiles::grid(width, height, visible, self.options.tile);
                if grid.is_empty() {
                    continue;
                }
                let ready = grid.iter().all(|rect| {
                    self.key(&page, *rect)
                        .is_some_and(|key| keys.contains(&key))
                });
                if ready && page.page == 1 && overlap * 2 >= h.min(i64::from(height)) {
                    first = !pilot.first_page.replace(true);
                }
                let state = if ready {
                    "ready"
                } else if keys.iter().any(|key| key.page as usize == page.page) {
                    "stale"
                } else {
                    "blank"
                };
                // How sharp the page is: the size of the pictures that fill its visible part,
                // against its own size now. Sharper ones that leave a gap do not count.
                let size = |key: &TileKey| f64::from(key.raster.0.max(key.raster.1));
                let mut shown: Vec<_> = (keys.iter())
                    .filter(|key| key.page as usize == page.page)
                    .collect();
                shown.sort_by(|a, b| size(b).total_cmp(&size(a)));
                let mut rects = Vec::new();
                let filled = shown.iter().find(|key| {
                    let across = f64::from(width) / f64::from(key.raster.0.max(1));
                    let down = f64::from(height) / f64::from(key.raster.1.max(1));
                    let [kx, ky, kw, kh] = key.rect.map(f64::from);
                    let (x0, y0) = ((kx * across).floor(), (ky * down).floor());
                    let (x1, y1) = (((kx + kw) * across).ceil(), ((ky + kh) * down).ceil());
                    rects.push([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]);
                    let part = [
                        visible[0].max(0) as u64,
                        visible[1].max(0) as u64,
                        visible[2].min(i64::from(width)) as u64,
                        visible[3].min(i64::from(height)) as u64,
                    ];
                    tiles::rects_cover_box(&rects, part)
                });
                let drawn = filled.map_or(0.0, |key| size(key)) / f64::from(width.max(height));
                let sharpest =
                    shown.first().map_or(0.0, |key| size(key)) / f64::from(width.max(height));
                pages.push(json!({"page":page.page,"rect":[x+left,y+top,width,height],
                    "state":state,"drawn":drawn,"sharpest":sharpest}));
            }
        }
        let size = window.viewport_size();
        let (adapter, software) = adapter(window);
        pilot.send(json!({
            "event":"paint","at":at,"input":pilot.input,"prepareMs":self.last_prepare_ms,
            "shell":self.focus.is_focused(window),"first":first,"failed":matches!(self.status, Status::Failed(_)),
            "displayServer":display_server(cx),
            "backend":*BACKEND.lock().unwrap(),
            "adapter":adapter,
            "software":software,
            "size":[device(size.width),device(size.height)],"viewport":[x,y,w,h],"scale":sf,
            "pageCount":self.pages().len(),"pages":pages,"currentPage":self.page,
            "scroll":{"top":self.scroll.top,"left":self.scroll.left},
            "zoom":self.geometry.as_ref().map(|_| self.scale(self.viewport)),
            "fit":matches!(self.zoom, Zoom::FitWidth)
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_bounded_ordered_viewer_commands_are_accepted() {
        let read = |mut bytes: &[u8]| read_request(&mut bytes, 1);
        assert!(matches!(
            read(b"{\"id\":1,\"input\":{\"cmd\":\"zoom\",\"factor\":2.1}}\n"),
            Some(Command::Zoom { .. })
        ));
        assert!(read(b"{\"id\":2,\"input\":{\"cmd\":\"fitWidth\"}}\n").is_none());
        assert!(read(b"{\"id\":1,\"input\":{\"cmd\":\"wheel\",\"dx\":0,\"dy\":100,\"x\":2,\"y\":0,\"zoom\":true}}\n").is_none());
        assert!(read(&[b' '; 2048]).is_none());
    }
}
