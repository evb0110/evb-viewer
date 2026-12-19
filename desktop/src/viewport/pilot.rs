//! Linux M07. One explicitly requested harness child, inherited pipes only.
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
    os::unix::fs::FileTypeExt,
    sync::{Mutex, mpsc::SyncSender},
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

static BACKEND: Mutex<Option<&str>> = Mutex::new(None);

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

pub(crate) fn enable() {
    let pipe = |fd| {
        std::fs::metadata(format!("/proc/self/fd/{fd}")).is_ok_and(|meta| {
            let kind = meta.file_type();
            kind.is_fifo() || kind.is_socket()
        })
    };
    if !pipe(0) || !pipe(1) || log::set_logger(&GraphicsLog).is_err() {
        std::process::exit(2);
    }
    log::set_max_level(log::LevelFilter::Info);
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
        Command::Zoom { factor } if !(0.1..=10.).contains(&factor) => None,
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
                                modifiers: Modifiers {
                                    control: zoom,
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
        let delta = event.delta.pixel_delta(px(super::LINE));
        self.wheel = Some(json!({
            "dx": -f32::from(delta.x), "dy": -f32::from(delta.y),
            "x": (f32::from(event.position.x) - origin.0) / viewport.0 as f32,
            "y": (f32::from(event.position.y) - origin.1) / viewport.1 as f32,
            "zoom": event.modifiers.control,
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
                pages.push(
                    json!({"page":page.page,"rect":[x+left,y+top,width,height],"state":state}),
                );
            }
        }
        let size = window.viewport_size();
        let gpu = window.gpu_specs();
        pilot.send(json!({
            "event":"paint","at":at,"input":pilot.input,
            "shell":self.focus.is_focused(window),"first":first,"failed":matches!(self.status, Status::Failed(_)),
            "displayServer":cx.compositor_name().to_ascii_lowercase(),
            "backend":*BACKEND.lock().unwrap(),
            "adapter":gpu.as_ref().map(|gpu| &gpu.device_name),
            "software":gpu.as_ref().map(|gpu| gpu.is_software_emulated),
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
