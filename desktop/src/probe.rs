//! `evb-viewer-next --probe [LOG]` (M03 toolkit gate): an image that is
//! regenerated at the window's device size, a multiline text field, two
//! buttons and a list. It logs the graphics backend and adapter at start, and
//! one line per state change, to stderr and to LOG when given.
mod field;
pub mod teardown;

use crate::text_layout::BaseDirection;
use field::Field;
use gpui::{
    App, AppContext, Bounds, Context, Corners, DevicePixels, Entity, FocusHandle, Focusable,
    KeyBinding, RenderImage, Role, SharedString, Size, TitlebarOptions, Window, WindowBounds,
    WindowOptions, actions, canvas, div, prelude::*, px, rgb, size,
};
use std::{
    borrow::Cow,
    fs::File,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

actions!(probe, [FocusNext, FocusPrevious]);

const WIDTHS: [f32; 4] = [200.0, 240.0, 280.0, 360.0];

/// The vectors of section 8.2, each alone and mixed.
pub(crate) const SAMPLES: [(&str, &str); 6] = [
    (
        "Arabic wrap",
        "هذا نص عربي طويل لاختبار التفاف الأسطر من اليمين إلى اليسار",
    ),
    ("Pointed Syriac", "ܫܠܳܡܳܐ"),
    ("Hebrew", "עולם"),
    (
        "Latin, punctuation and digits",
        "Page 12, line 3: (see 4.5)!",
    ),
    (
        "Mixed paragraph",
        "Arabic هذا نص, Syriac ܫܠܳܡܳܐ, Hebrew עולם 2026 (v1.2).",
    ),
    (
        "Mixed, right-to-left first",
        "עולם 2026 (v1.2) ܫܠܳܡܳܐ and هذا نص.",
    ),
];

struct ProbeLog {
    start: Instant,
    file: Option<Mutex<File>>,
}

impl log::Log for ProbeLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        let target = metadata.target();
        metadata.level() <= log::Level::Warn
            || metadata.level() <= log::Level::Info
                && (target.starts_with("probe") || target.starts_with("gpui"))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{:9.3} {:5} {}: {}\n",
            self.start.elapsed().as_secs_f64(),
            record.level(),
            record.target(),
            record.args()
        );
        eprint!("{line}");
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    fn flush(&self) {}
}

fn backend() -> String {
    #[cfg(target_os = "macos")]
    {
        use objc2_metal::{MTLCopyAllDevices, MTLDevice};
        // The device GPUI's Metal renderer picks: not removable, low power first.
        let name = MTLCopyAllDevices()
            .iter()
            .min_by_key(|device| (device.isRemovable(), !device.isLowPower()))
            .map(|device| device.name().to_string())
            .unwrap_or_else(|| "system default".into());
        format!("Metal, device {name}")
    }
    #[cfg(target_os = "windows")]
    {
        "Direct3D 11 (gpui_renderer_d3d11)".into()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let server = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "Wayland"
        } else {
            "X11"
        };
        format!("wgpu (gpui_renderer_wgpu), display server {server}")
    }
}

struct Probe {
    field: Entity<Field>,
    focus_handle: FocusHandle,
    sample: Option<usize>,
    renders: u64,
    image: Option<Arc<RenderImage>>,
    stale_images: Vec<Arc<RenderImage>>,
    images: u64,
    scale: f32,
    logged_gpu: bool,
}

impl Probe {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(Field::new);
        window.focus(&field.focus_handle(cx), cx);
        cx.observe_window_bounds(window, |probe: &mut Self, window, _| {
            let bounds = window.bounds();
            log::info!(
                target: "probe",
                "window bounds {:.0}x{:.0} at {:.0},{:.0} scale {}",
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                window.scale_factor()
            );
            probe.scale = window.scale_factor();
        })
        .detach();
        Self {
            field,
            focus_handle: cx.focus_handle(),
            sample: None,
            renders: 0,
            image: None,
            stale_images: Vec::new(),
            images: 0,
            scale: window.scale_factor(),
            logged_gpu: false,
        }
    }

    /// The image for a device size, regenerated whenever the size changes.
    fn image_for(&mut self, device: Size<DevicePixels>) -> Arc<RenderImage> {
        if let Some(image) = &self.image
            && image.size(0) == device
        {
            return image.clone();
        }
        let width = device.width.0.clamp(1, 8192) as u32;
        let height = device.height.0.clamp(1, 8192) as u32;
        self.images += 1;
        let generation = self.images as u32;
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let checker = ((x / 32) + (y / 32) + generation).is_multiple_of(2);
                let border = x < 4 || y < 4 || x + 4 >= width || y + 4 >= height;
                let (r, g, b) = if border {
                    (0xd0, 0x02, 0x1b)
                } else {
                    let r = (x * 255 / width.max(1)) as u8;
                    let g = (y * 255 / height.max(1)) as u8;
                    let b = if checker { 0xc0 } else { 0x60 };
                    (r, g, b)
                };
                // GPUI images are BGRA.
                bytes.extend_from_slice(&[b, g, r, 0xff]);
            }
        }
        let buffer = image::RgbaImage::from_raw(width, height, bytes).expect("sized buffer");
        let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
        log::info!(target: "probe", "image {generation} generated {width}x{height} device px");
        if let Some(old) = self.image.replace(image.clone()) {
            self.stale_images.push(old);
        }
        image
    }

    fn load_sample(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.sample = Some(index);
        log::info!(target: "probe", "list select {index} {:?}", SAMPLES[index].0);
        self.field
            .update(cx, |field, cx| field.set_text(SAMPLES[index].1, window, cx));
        window.focus(&self.field.focus_handle(cx), cx);
        cx.notify();
    }

    fn cycle_width(&mut self, cx: &mut Context<Self>) {
        self.field.update(cx, |field, cx| {
            let next = WIDTHS
                .iter()
                .position(|w| *w == field.width)
                .map_or(0, |i| (i + 1) % WIDTHS.len());
            field.width = WIDTHS[next];
            log::info!(target: "probe", "button width {}", field.width);
            cx.notify();
        });
        cx.notify();
    }

    fn cycle_direction(&mut self, cx: &mut Context<Self>) {
        self.field.update(cx, |field, cx| {
            field.direction = match field.direction {
                BaseDirection::Auto => BaseDirection::Ltr,
                BaseDirection::Ltr => BaseDirection::Rtl,
                BaseDirection::Rtl => BaseDirection::Auto,
            };
            log::info!(target: "probe", "button direction {:?}", field.direction);
            cx.notify();
        });
        cx.notify();
    }

    fn button(id: &'static str, label: String) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(SharedString::from(label.clone()))
            .focusable()
            .tab_stop(true)
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x5a5a5a))
            .bg(rgb(0xe8e8e8))
            .cursor_pointer()
            .child(label)
    }
}

impl Render for Probe {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        if !self.logged_gpu {
            self.logged_gpu = true;
            match window.gpu_specs() {
                Some(gpu) => log::info!(
                    target: "probe",
                    "adapter {:?} driver {:?} {:?} {}",
                    gpu.device_name,
                    gpu.driver_name,
                    gpu.driver_info,
                    if gpu.is_software_emulated { "software" } else { "hardware" }
                ),
                None => log::info!(target: "probe", "adapter not reported by the platform window"),
            }
        }
        if window.scale_factor() != self.scale {
            log::info!(target: "probe", "scale changed {} -> {}", self.scale, window.scale_factor());
            self.scale = window.scale_factor();
        }
        for old in self.stale_images.drain(..) {
            window.drop_image(old).ok();
        }
        let viewport = window.viewport_size();
        let overlay = format!(
            "render {} · image {} · {:.0}×{:.0} pt · scale {}",
            self.renders,
            self.images,
            f32::from(viewport.width),
            f32::from(viewport.height),
            window.scale_factor()
        );
        let field = self.field.read(cx);
        let width = field.width;
        let direction = field.direction;
        let text = SharedString::from(field.text().to_string());
        let entity = cx.entity();
        div()
            .id("probe")
            .role(Role::Application)
            .aria_label("EVB Viewer Next probe")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrevious, window, cx| window.focus_prev(cx)))
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(0xf4f4f4))
            .text_color(rgb(0x1f1f1f))
            .font_family("DejaVu Sans")
            .child(
                div()
                    .id("probe-image")
                    .role(Role::Image)
                    .aria_label("Redrawn image")
                    .flex_1()
                    .h_full()
                    .relative()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let scale = window.scale_factor();
                                let device = size(
                                    DevicePixels(
                                        (f32::from(bounds.size.width) * scale).round() as i32
                                    ),
                                    DevicePixels(
                                        (f32::from(bounds.size.height) * scale).round() as i32
                                    ),
                                );
                                let image = entity.update(cx, |probe, _| probe.image_for(device));
                                window
                                    .paint_image(
                                        bounds,
                                        bounds,
                                        Corners::default(),
                                        image,
                                        0,
                                        false,
                                    )
                                    .ok();
                            },
                        )
                        .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_2()
                            .left_2()
                            .px_2()
                            .bg(rgb(0xffffff))
                            .text_size(px(14.0))
                            .child(overlay),
                    ),
            )
            .child(
                div()
                    .w(px(440.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .text_size(px(14.0))
                    .child(self.field.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                Self::button("width-button", format!("Width {width:.0} px"))
                                    .on_click(cx.listener(|probe, _, _, cx| probe.cycle_width(cx))),
                            )
                            .child(
                                Self::button(
                                    "direction-button",
                                    format!("Direction {direction:?}"),
                                )
                                .on_click(cx.listener(|probe, _, _, cx| probe.cycle_direction(cx))),
                            ),
                    )
                    .child(
                        div()
                            .text_color(rgb(0x5a5a5a))
                            .child("GPUI text element, same text and width:"),
                    )
                    .child(
                        div()
                            .id("stock-text")
                            .w(px(width))
                            .h(px(field::LINE_HEIGHT * 6.0))
                            .overflow_hidden()
                            .text_size(px(field::FONT_SIZE))
                            .line_height(px(field::LINE_HEIGHT))
                            .bg(rgb(0xffffff))
                            .child(text),
                    )
                    .child(
                        div()
                            .id("samples")
                            .role(Role::List)
                            .aria_label("Samples")
                            .flex()
                            .flex_col()
                            .children(SAMPLES.iter().enumerate().map(|(index, (name, _))| {
                                let selected = self.sample == Some(index);
                                div()
                                    .id(("sample", index))
                                    .role(Role::ListItem)
                                    .aria_label(*name)
                                    .aria_selected(selected)
                                    .aria_position_in_set(index + 1)
                                    .aria_size_of_set(SAMPLES.len())
                                    .focusable()
                                    .tab_stop(true)
                                    .px_2()
                                    .py(px(3.0))
                                    .cursor_pointer()
                                    .when(selected, |item| item.bg(rgb(0xcfe0f5)))
                                    .on_click(cx.listener(move |probe, _, window, cx| {
                                        probe.load_sample(index, window, cx)
                                    }))
                                    .child(*name)
                            })),
                    ),
            )
    }
}

/// The engine's FreeText faces (`native/pdf-page-ops` `text_box_font.rs`).
pub(crate) fn freetext_fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/DejaVuSans.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/NotoSansHebrew-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/NotoSansSyriac-Regular.ttf"
        )),
    ]
}

fn bind_keys(cx: &mut App) {
    use field::*;
    let context = Some(CONTEXT);
    // GPUI resolves "secondary" only for keymaps parsed with an OS.
    macro_rules! secondary {
        ($key:literal) => {
            if cfg!(target_os = "macos") {
                concat!("cmd-", $key)
            } else {
                concat!("ctrl-", $key)
            }
        };
    }
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrevious, None),
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("up", Up, context),
        KeyBinding::new("down", Down, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("shift-up", SelectUp, context),
        KeyBinding::new("shift-down", SelectDown, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("shift-home", SelectHome, context),
        KeyBinding::new("shift-end", SelectEnd, context),
        KeyBinding::new("enter", Newline, context),
        KeyBinding::new(secondary!("a"), SelectAll, context),
        KeyBinding::new(secondary!("c"), Copy, context),
        KeyBinding::new(secondary!("x"), Cut, context),
        KeyBinding::new(secondary!("v"), Paste, context),
        KeyBinding::new(secondary!("z"), Undo, context),
        KeyBinding::new(secondary!("shift-z"), Redo, context),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-left", Home, context),
        KeyBinding::new("cmd-right", End, context),
        KeyBinding::new("cmd-shift-left", SelectHome, context),
        KeyBinding::new("cmd-shift-right", SelectEnd, context),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("ctrl-y", Redo, context)]);
}

/// `origin` places the window on the display attached last; agents use it to
/// open the window on a virtual display instead of the user's screen.
pub fn run(log_path: Option<PathBuf>, origin: Option<(f32, f32)>) {
    let file = log_path.and_then(|path| match File::create(&path) {
        Ok(file) => Some(Mutex::new(file)),
        Err(error) => {
            eprintln!("evb-viewer-next: cannot write {}: {error}", path.display());
            None
        }
    });
    if log::set_boxed_logger(Box::new(ProbeLog {
        start: Instant::now(),
        file,
    }))
    .is_ok()
    {
        log::set_max_level(log::LevelFilter::Info);
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(target: "probe", "panic {info}");
        default_hook(info);
        // A panic unwinding out of an AppKit callback becomes an uncaught
        // Objective-C exception and a crash dialog. The probe exits instead.
        std::process::exit(70);
    }));
    log::info!(
        target: "probe",
        "start evb-viewer-next {} {} {} backend {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        backend()
    );
    gpui_platform::application().run(move |cx: &mut App| {
        if let Err(error) = cx.text_system().add_fonts(freetext_fonts()) {
            log::warn!(target: "probe", "cannot load the FreeText fonts: {error:#}");
        }
        bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                log::info!(target: "probe", "window closed, quitting");
                cx.quit();
            }
        })
        .detach();
        let window_size = size(px(900.0), px(640.0));
        for display in cx.displays() {
            let bounds = display.bounds();
            log::info!(
                target: "probe",
                "display {:?} {:.0}x{:.0}",
                display.id(),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height)
            );
        }
        // GPUI gives display-local bounds, so the origin is on the display
        // attached last: the agent's virtual display, when there is one.
        let placed = origin.and_then(|(x, y)| {
            let display = cx.displays().into_iter().last()?;
            Some((
                display.id(),
                Bounds::new(gpui::point(px(x), px(y)), window_size),
            ))
        });
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(match placed {
                Some((_, bounds)) => bounds,
                None => Bounds::centered(None, window_size, cx),
            })),
            display_id: placed.map(|(id, _)| id),
            titlebar: Some(TitlebarOptions {
                title: Some("EVB Viewer Next probe".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = cx.open_window(options, |window, cx| cx.new(|cx| Probe::new(window, cx)));
        cx.spawn(async move |cx| match window.await {
            Ok(_) => log::info!(target: "probe", "window open"),
            Err(error) => {
                log::error!(target: "probe", "cannot open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
