//! The DjVu side of `evb-engine view` (M06 and section 5.4 of
//! `docs/gpui-migration.md`). A session keeps the document's index and one
//! decoded page between requests, reads only the sibling components the UI
//! authorized at `open`, and cuts tiles from one retained conversion per page
//! and target size.
use super::Document;
use crate::{
    djvu_read::{component_inputs, ComponentInputs, DjvuReadTask, DjvuRenderMode, DjvuSource},
    Result,
};
use evb_djvu::{Mode, Rectangle, TileCache, TileKey};
use evb_native_support::{job, NativeError, NativeErrorCode};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom, Write},
    time::SystemTime,
};

/// Multi-page RGB ceiling for one DjVu view session, owned by the reader:
/// - `<= 2 GiB` (or unknown): 32 MiB
/// - `<= 4 GiB`: 40 MiB
/// - `> 4 GiB` (8 GiB, 36 GiB, ...): 128 MiB (keeps the page in view and the next)
///
/// One page in view up to [`MAX_PAGE_RETAIN_BYTES`] is still retained alone
/// after evicting earlier pages so scrolling a 400-600 dpi page shares one
/// decode instead of re-decoding per tile. A page larger than that is rendered
/// per rectangle instead.
const MAX_PAGE_RETAIN_BYTES: usize = 128 << 20;

fn tile_budget(total_mb: Option<usize>, memory_mb: Option<usize>) -> usize {
    match total_mb.or(memory_mb) {
        None | Some(..=2048) => 32 << 20,
        Some(..=4096) => 40 << 20,
        Some(_) => MAX_PAGE_RETAIN_BYTES,
    }
}
/// The tile limits of the PDF executor.
const MAX_TILE_SIDE: u32 = 32_768;
const MAX_TILE_PIXELS: u64 = 16_777_216;

/// A sibling file the UI authorized for an indirect document, by the
/// component name its index uses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ComponentGrant {
    name: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RenderRequest {
    pub(super) generation: u64,
    page: u32,
    #[serde(default)]
    mode: Option<DjvuRenderMode>,
    /// The page's size after `rotation`.
    width: u32,
    height: u32,
    /// Clockwise degrees: 0, 90, 180 or 270.
    #[serde(default)]
    rotation: u16,
    /// `[x, y, width, height]` on the rotated page.
    pub(super) rect: [u32; 4],
    /// The most payload bytes the UI admits for this tile.
    max_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PageSize {
    width: u32,
    height: u32,
    dpi: u32,
    /// Degrees from the page's raw pixels, where its text zones are, to
    /// upright.
    rotation: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Opened {
    /// Counts successful DjVu opens in this process. Every reply of the
    /// session carries it, so the UI can drop results of an earlier one.
    epoch: u64,
    page_count: usize,
    doc_type: &'static str,
    /// Upright page sizes. `None` for a page whose component cannot be read.
    pages: Vec<Option<PageSize>>,
}

/// Work done since the session opened, for section 5.4's accounting.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Counters {
    epoch: u64,
    component_reads: u64,
    decodes: u64,
    retained_bytes: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tile {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) stride: u32,
    pub(super) format: &'static str,
    pub(super) present: bool,
    pub(super) counters: Counters,
}

/// What a component's file was at `open`: length, modification time and, on
/// Unix, its identity, so a replacement that preserves both is still refused.
#[derive(PartialEq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
}

impl Stamp {
    fn of(metadata: &Metadata) -> Option<Self> {
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            file: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        })
    }
}

/// One authorized component. `stamp` is `None` if it was unreadable at `open`.
struct Component {
    name: String,
    path: String,
    stamp: Option<Stamp>,
}

impl Component {
    /// The component's stamp, refused when the file went missing, was
    /// replaced or changed after `open`.
    fn stamp(&self) -> io::Result<&Stamp> {
        let Some(stamp) = &self.stamp else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("The DjVu component {} is missing", self.name),
            ));
        };
        self.check(fs::metadata(&self.path), stamp)?;
        Ok(stamp)
    }

    fn check(&self, metadata: io::Result<Metadata>, stamp: &Stamp) -> io::Result<()> {
        if metadata.ok().and_then(|m| Stamp::of(&m)).as_ref() == Some(stamp) {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "The DjVu component {} changed after the document was opened",
            self.name
        )))
    }
}

/// The last component read. An indirect book has a file per page, more than a
/// process may hold open (256 for an app started from the macOS Dock).
type OpenComponent = RefCell<Option<(usize, File)>>;

/// Input 0 is the document, input `i` the `i`-th authorized component.
struct Sources<'a> {
    document: &'a Document,
    components: &'a [Component],
    current: &'a OpenComponent,
}

impl Sources<'_> {
    fn component(&self, index: usize) -> io::Result<&Component> {
        self.components
            .get(index - 1)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
    }
}

impl job::Host for Sources<'_> {
    fn input_len(&self, index: usize) -> io::Result<u64> {
        match index {
            0 => Ok(self.document.len),
            _ => Ok(self.component(index)?.stamp()?.len),
        }
    }

    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let len = self.input_len(index)?;
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > len)
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut read = |mut file: &File| {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(buffer)
        };
        if index == 0 {
            return read(&self.document.file);
        }
        let mut current = self.current.borrow_mut();
        if let Some((open, file)) = current.as_ref() {
            if *open == index {
                return read(file);
            }
        }
        current.take();
        let component = self.component(index)?;
        let file = File::open(&component.path)?;
        // The path may have been replaced since `input_len` looked at it.
        component.check(file.metadata(), component.stamp()?)?;
        read(&current.insert((index, file)).1)
    }

    fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "A view session renders pages with djvuRender",
        ))
    }

    fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn rename(&self, _: &str, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove(&self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn progress(&self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }

    fn workers(&self) -> usize {
        1
    }
}

pub(super) struct Session {
    components: Vec<Component>,
    current: OpenComponent,
    inputs: ComponentInputs,
    source: DjvuSource,
    tiles: TileCache,
    epoch: u64,
}

pub(super) fn is_djvu(file: &File) -> io::Result<bool> {
    let mut magic = [0; 8];
    let mut file = file;
    file.seek(SeekFrom::Start(0))?;
    let read = file.read(&mut magic)?;
    Ok(read == magic.len() && &magic == b"AT&TFORM")
}

/// The view protocol otherwise treats every non-DjVu file as a PDF.
/// For a rejected DjVu open, use the same first kilobyte as
/// `documentOpenFileTypes.ts` to explain what was downloaded.
pub(super) fn rejected_download(path: &str, mut file: &File) -> io::Result<Option<&'static str>> {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\u{feff}'));
    if !extension.eq_ignore_ascii_case("djvu") && !extension.eq_ignore_ascii_case("djv") {
        return Ok(None);
    }
    file.rewind()?;
    let mut head = Vec::new();
    file.take(1024).read_to_end(&mut head)?;
    let code = if head.is_empty() {
        "not-djvu-empty"
    } else if head.starts_with(b"FORM") || head.starts_with(b"SDJVFORM") {
        "invalid-djvu"
    } else if html(&head) {
        "not-djvu-html"
    } else if head.windows(5).any(|bytes| bytes == b"%PDF-") {
        "not-djvu-pdf"
    } else if matches!(
        &head[..],
        [b'P', b'K', 3, 4, ..] | [b'P', b'K', 5, 6, ..] | [b'P', b'K', 7, 8, ..]
    ) {
        "not-djvu-zip"
    } else {
        "not-djvu"
    };
    Ok(Some(code))
}

fn html(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let start = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    let mut words = start.split(|c: char| c.is_ascii_whitespace() || c == '>');
    match words.next() {
        Some("<html" | "<head" | "<body") => true,
        Some("<!doctype") => words.find(|word| !word.is_empty()) == Some("html"),
        _ => false,
    }
}

impl Session {
    pub(super) fn open(
        document: &Document,
        grants: Vec<ComponentGrant>,
        epoch: u64,
        total_mb: Option<usize>,
        memory_mb: Option<usize>,
    ) -> Result<(Self, Opened)> {
        let mut seen = BTreeSet::new();
        if let Some(grant) = grants
            .iter()
            .find(|grant| !seen.insert(grant.name.as_str()))
        {
            return Err(NativeError::new(
                NativeErrorCode::InvalidRequest,
                format!("The DjVu component {} is granted twice", grant.name),
            )
            .into());
        }
        let components = grants
            .into_iter()
            .map(|ComponentGrant { name, path }| {
                let stamp = File::open(&path)
                    .and_then(|file| file.metadata())
                    .ok()
                    .and_then(|metadata| Stamp::of(&metadata));
                Component { name, path, stamp }
            })
            .collect::<Vec<_>>();
        let inputs = component_inputs(components.iter().map(|component| component.name.as_str()));
        let current = OpenComponent::default();
        let sources = Sources {
            document,
            components: &components,
            current: &current,
        };
        let mut source = DjvuSource::open(&sources)?;
        let pages = (1..=source.page_count())
            .map(|page| {
                let size = source.page_size(&sources, &inputs, page).ok()?;
                Some(PageSize {
                    width: size.width,
                    height: size.height,
                    dpi: size.dpi,
                    rotation: size.rotation,
                })
            })
            .collect();
        let opened = Opened {
            epoch,
            page_count: source.page_count(),
            doc_type: source.doc_type(),
            pages,
        };
        let session = Self {
            components,
            current,
            inputs,
            source,
            tiles: TileCache::new(tile_budget(total_mb, memory_mb))
                .with_page_limit(MAX_PAGE_RETAIN_BYTES),
            epoch,
        };
        Ok((session, opened))
    }

    pub(super) fn render(
        &mut self,
        document: &Document,
        request: &RenderRequest,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(Tile, Vec<u8>)> {
        let [x, y, width, height] = request.rect;
        if width > MAX_TILE_SIDE
            || height > MAX_TILE_SIDE
            || u64::from(width) * u64::from(height) > MAX_TILE_PIXELS
        {
            return Err(NativeError::new(
                NativeErrorCode::InvalidRequest,
                "The DjVu tile exceeds the tile limits",
            )
            .into());
        }
        if u64::from(width) * u64::from(height) * 4 > request.max_bytes {
            return Err(NativeError::new(
                NativeErrorCode::InvalidRequest,
                "The DjVu tile exceeds its byte allowance",
            )
            .into());
        }
        let (upright_width, upright_height) = match request.rotation {
            90 | 270 => (request.height, request.width),
            _ => (request.width, request.height),
        };
        let key = TileKey {
            page: usize::try_from(request.page)?,
            mode: request.mode.map_or(Mode::Color, Mode::from),
            width: usize::try_from(upright_width)?,
            height: usize::try_from(upright_height)?,
        };
        let rect = Rectangle {
            x: usize::try_from(x)?,
            y: usize::try_from(y)?,
            width: usize::try_from(width)?,
            height: usize::try_from(height)?,
        };
        let sources = Sources {
            document,
            components: &self.components,
            current: &self.current,
        };
        let (source, inputs) = (&mut self.source, &self.inputs);
        let tile = self.tiles.tile_cancellable(
            key,
            request.rotation,
            rect,
            || source.page(&sources, inputs, key.page),
            cancelled,
        )?;
        let reply = Tile {
            x,
            y,
            width,
            height,
            stride: width * 4,
            format: "rgba8",
            present: tile.present,
            counters: Counters {
                epoch: self.epoch,
                component_reads: self.source.component_reads,
                decodes: self.tiles.decodes(),
                retained_bytes: self.tiles.retained_bytes(),
            },
        };
        Ok((reply, tile.bytes))
    }

    pub(super) fn read(&mut self, document: &Document, task: &DjvuReadTask) -> Result<String> {
        let sources = Sources {
            document,
            components: &self.components,
            current: &self.current,
        };
        let report = self.source.answer(&sources, &self.inputs, task)?;
        Ok(serde_json::to_string(&report)?)
    }

    pub(super) fn release(&mut self) {
        self.tiles.release();
        self.source.clear();
        self.current.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_budget_matches_host_tiers() {
        assert_eq!(tile_budget(None, None), 32 << 20);
        assert_eq!(tile_budget(Some(2048), Some(1500)), 32 << 20);
        assert_eq!(tile_budget(Some(4096), Some(3000)), 40 << 20);
        assert_eq!(tile_budget(Some(8192), Some(3000)), 128 << 20);
        assert_eq!(tile_budget(Some(36864), Some(20000)), 128 << 20);
        assert_eq!(tile_budget(None, Some(4096)), 40 << 20);
    }
}
