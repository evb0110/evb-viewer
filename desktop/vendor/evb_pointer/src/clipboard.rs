//! What the program wants from the clipboard. GPUI's read has no parameter for it, and the owner
//! may need seconds for a picture that a text field throws away.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Wanted {
    /// The text, or the picture when the owner has no text.
    #[default]
    Any,
    Text,
    Picture,
}

thread_local! {
    static CURRENT: Cell<Wanted> = const { Cell::new(Wanted::Any) };
}

/// Read by the platform while it reads the clipboard. A platform that has both at hand ignores it.
pub fn wanted() -> Wanted {
    CURRENT.get()
}

impl Wanted {
    pub fn read<T>(self, read: impl FnOnce() -> T) -> T {
        CURRENT.set(self);
        let item = read();
        CURRENT.set(Wanted::Any);
        item
    }
}
