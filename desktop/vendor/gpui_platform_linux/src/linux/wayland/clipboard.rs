use std::{
    fs::File,
    io::{ErrorKind, Write},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};

use calloop::{LoopHandle, PostAction};
use evb_pointer::clipboard::{Wanted, wanted};
use filedescriptor::Pipe;
use strum::IntoEnumIterator;
use wayland_client::{Connection, protocol::wl_data_offer::WlDataOffer};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use crate::linux::platform::{PIPE_READ_TIMEOUT, read_fd_with_timeout};
use gpui::{ClipboardEntry, ClipboardItem, Image, ImageFormat, hash};

/// Text mime types that we'll offer to other programs.
pub(crate) const TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub(crate) const FILE_LIST_MIME_TYPE: &str = "text/uri-list";

/// Text mime types that we'll accept from other programs.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "UTF8_STRING"];

pub(crate) struct Clipboard {
    connection: Connection,
    loop_handle: LoopHandle<'static, ()>,
    self_mime: String,

    // Internal clipboard
    contents: Option<ClipboardItem>,
    primary_contents: Option<ClipboardItem>,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    /// Set by a copy until the compositor names the new owner. `current_offer` is the old one's.
    awaiting_offer: bool,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Vec<u8>> {
        let pipe = Pipe::new().unwrap();
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        match read_fd_with_timeout(fd, PIPE_READ_TIMEOUT) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading clipboard pipe: {err:?}");
                None
            }
        }
    }

    /// Asks the owner for one kind only. Programs copy text with a picture of it, and a slow
    /// picture would hold the window while a field waits for the text.
    fn read(&self, wanted: Wanted, connection: &Connection) -> Option<ClipboardItem> {
        let has_text = self.text_mime_type().is_some();
        match wanted {
            Wanted::Text => self.read_text(connection),
            Wanted::Any if has_text => self.read_text(connection),
            Wanted::Any | Wanted::Picture => self.read_image(connection),
        }
    }

    /// What an earlier read got, when the same request would get it again.
    fn cached(&self, wanted: Wanted, cached: &Option<ClipboardItem>) -> Option<ClipboardItem> {
        let picture = match wanted {
            Wanted::Text => false,
            Wanted::Any => self.text_mime_type().is_none(),
            Wanted::Picture => true,
        };
        let is_wanted = |entry: &ClipboardEntry| match entry {
            ClipboardEntry::Image(_) => picture,
            _ => !picture,
        };
        let item = cached.as_ref()?;
        item.entries().iter().any(is_wanted).then(|| item.clone())
    }

    fn text_mime_type(&self) -> Option<&String> {
        self.mime_types
            .iter()
            .find(|mime_type| ALLOWED_TEXT_MIME_TYPES.contains(&mime_type.as_str()))
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        let mime_type = self.text_mime_type()?;
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return None;
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Some(ClipboardItem::new_string(result))
    }

    /// Asks for one format only, so that an owner that does not answer costs one time-out.
    fn read_image(&self, connection: &Connection) -> Option<ClipboardItem> {
        let format = ImageFormat::iter().find(|format| self.has_mime_type(format.mime_type()))?;
        let bytes = self.read_bytes(connection, format.mime_type())?;
        let id = hash(&bytes);
        Some(ClipboardItem {
            entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
        })
    }
}

impl Clipboard {
    pub fn new(connection: Connection, loop_handle: LoopHandle<'static, ()>) -> Self {
        Self {
            connection,
            loop_handle,
            self_mime: format!("pid/{}", std::process::id()),

            contents: None,
            primary_contents: None,

            cached_read: None,
            current_offer: None,
            awaiting_offer: false,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn set(&mut self, item: ClipboardItem) {
        self.contents = Some(item);
        self.awaiting_offer = true;
    }

    pub fn set_primary(&mut self, item: ClipboardItem) {
        self.primary_contents = Some(item);
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        self.cached_read = None;
        self.current_offer = data_offer;
        self.awaiting_offer = false;
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn send(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self.contents.as_ref().and_then(|contents| contents.text()) {
            self.send_bytes(fd, text.as_bytes().to_owned());
        }
    }

    pub fn send_primary(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self
            .primary_contents
            .as_ref()
            .and_then(|contents| contents.text())
        {
            self.send_bytes(fd, text.as_bytes().to_owned());
        }
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        if self.awaiting_offer {
            return self.contents.clone();
        }
        let offer = self.current_offer.as_ref()?;
        let wanted = wanted();
        if let Some(cached) = offer.cached(wanted, &self.cached_read) {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.contents.clone();
        }

        let item = offer.read(wanted, &self.connection)?;

        self.cached_read = Some(item.clone());
        Some(item)
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        let wanted = wanted();
        if let Some(cached) = offer.cached(wanted, &self.cached_primary_read) {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.primary_contents.clone();
        }

        let item = offer.read(wanted, &self.connection)?;

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }

    pub fn send_bytes(&self, fd: OwnedFd, bytes: Vec<u8>) {
        // The other program made the pipe, often a blocking one. A write to it would hold every
        // window until that program reads.
        // SAFETY: `fd` is open for as long as it is borrowed here.
        unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            if flags == -1
                || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == -1
            {
                log::error!(
                    "clipboard text not sent: {}",
                    std::io::Error::last_os_error()
                );
                return;
            }
        }
        let mut written = 0;
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(
                    File::from(fd),
                    calloop::Interest::WRITE,
                    calloop::Mode::Level,
                ),
                move |_, file, _| {
                    let file = unsafe { file.get_mut() };
                    loop {
                        match file.write(&bytes[written..]) {
                            Ok(n) if written + n == bytes.len() => {
                                written += n;
                                break Ok(PostAction::Remove);
                            }
                            Ok(n) => written += n,
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                break Ok(PostAction::Continue);
                            }
                            Err(_) => break Ok(PostAction::Remove),
                        }
                    }
                },
            )
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        io::Read,
        time::{Duration, Instant},
    };
    use wayland_client::Proxy;

    /// Writes the name of the type asked for. A slow type gets no answer: its pipe stays open.
    #[derive(Default)]
    struct Owner {
        slow: &'static str,
        asked: RefCell<Vec<String>>,
        unanswered: RefCell<Vec<OwnedFd>>,
    }

    impl ReceiveData for Owner {
        fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
            let fd = fd.try_clone_to_owned().unwrap();
            if !self.slow.is_empty() && mime_type.starts_with(self.slow) {
                self.unanswered.borrow_mut().push(fd);
            } else {
                File::from(fd).write_all(mime_type.as_bytes()).unwrap();
            }
            self.asked.borrow_mut().push(mime_type);
        }
    }

    fn offer(slow: &'static str, types: &[&str]) -> DataOffer<Owner> {
        let mut offer = DataOffer::new(Owner {
            slow,
            ..Owner::default()
        });
        for mime_type in types {
            offer.add_mime_type((*mime_type).to_owned());
        }
        offer
    }

    fn connection() -> (Connection, std::os::unix::net::UnixStream) {
        let (client, compositor) = std::os::unix::net::UnixStream::pair().unwrap();
        (Connection::from_socket(client).unwrap(), compositor)
    }

    fn is_png(item: &ClipboardItem) -> bool {
        matches!(item.entries(), [ClipboardEntry::Image(image)]
            if image.bytes == b"image/png" && image.format == ImageFormat::Png)
    }

    #[test]
    fn text_does_not_wait_for_a_slow_picture() {
        let (connection, _compositor) = connection();
        let cells = offer("image/", &["image/png", "image/bmp", "UTF8_STRING"]);
        let start = Instant::now();
        for wanted in [Wanted::Text, Wanted::Any] {
            let item = cells.read(wanted, &connection).unwrap();
            assert_eq!(item.text().as_deref(), Some("UTF8_STRING"));
        }
        let picture = offer("image/", &["image/png"]);
        assert!(picture.read(Wanted::Text, &connection).is_none());
        assert!(start.elapsed() < PIPE_READ_TIMEOUT / 4);
        assert_eq!(*cells.inner.asked.borrow(), ["UTF8_STRING", "UTF8_STRING"]);
        assert!(picture.inner.asked.borrow().is_empty());
    }

    #[test]
    fn a_slow_picture_costs_one_time_out() {
        let (connection, _compositor) = connection();
        let cells = offer("image/", &["image/png", "image/bmp", "UTF8_STRING"]);
        assert!(cells.read(Wanted::Picture, &connection).is_none());
        assert_eq!(*cells.inner.asked.borrow(), ["image/png"]);
    }

    #[test]
    fn a_picture_copied_with_its_address_is_read_on_request() {
        let (connection, _compositor) = connection();
        let both = offer("", &["UTF8_STRING", "image/png"]);
        assert!(is_png(&both.read(Wanted::Picture, &connection).unwrap()));
        let picture = offer("", &["image/png"]);
        assert!(is_png(&picture.read(Wanted::Any, &connection).unwrap()));
        assert!(
            offer("", &["text/html"])
                .read(Wanted::Any, &connection)
                .is_none()
        );
    }

    #[test]
    fn a_program_that_pastes_slowly_does_not_hold_the_window() {
        let (connection, _compositor) = connection();
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let clipboard = Clipboard::new(connection, event_loop.handle());
        let bytes: Vec<u8> = (0..1 << 20).map(|i| (i % 251) as u8).collect();
        let (mut read, write) = std::io::pipe().unwrap();
        clipboard.send_bytes(write.into(), bytes.clone());
        let pause = Duration::from_secs(2);
        let reader = std::thread::spawn(move || {
            std::thread::sleep(pause);
            let mut got = Vec::new();
            read.read_to_end(&mut got).unwrap();
            got
        });

        let start = Instant::now();
        event_loop.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(start.elapsed() < pause / 2);

        while !reader.is_finished() {
            event_loop
                .dispatch(Duration::from_millis(10), &mut ())
                .unwrap();
        }
        assert!(reader.join().unwrap() == bytes);
    }

    #[test]
    fn a_copy_can_be_read_back_before_the_compositor_answers() {
        let (connection, _compositor) = connection();
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let foreign = || {
            let mut offer = DataOffer::new(WlDataOffer::inert(connection.backend().downgrade()));
            offer.add_mime_type("UTF8_STRING".to_owned());
            Some(offer)
        };
        let mut clipboard = Clipboard::new(connection.clone(), event_loop.handle());
        let mine = ClipboardItem::new_string("/a/path.pdf".to_owned());
        clipboard.set_offer(foreign());
        clipboard.set(mine.clone());
        assert_eq!(clipboard.read(), Some(mine.clone()));
        clipboard.set_offer(foreign());
        assert_ne!(clipboard.read(), Some(mine));
    }

    #[test]
    fn a_cached_kind_does_not_answer_for_the_other() {
        let (connection, _compositor) = connection();
        let both = offer("", &["UTF8_STRING", "image/png"]);
        let text = both.read(Wanted::Text, &connection);
        let picture = both.read(Wanted::Picture, &connection);
        for (wanted, from_text, from_picture) in [
            (Wanted::Any, true, false),
            (Wanted::Text, true, false),
            (Wanted::Picture, false, true),
        ] {
            assert_eq!(both.cached(wanted, &text).is_some(), from_text);
            assert_eq!(both.cached(wanted, &picture).is_some(), from_picture);
        }
        let only = offer("", &["image/png"]);
        assert!(only.cached(Wanted::Any, &picture).is_some());
    }
}
