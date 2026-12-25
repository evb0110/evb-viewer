//! What the next Open dialog lists. GPUI's `PathPromptOptions` has no field
//! for it, so the platform reads it while it starts the dialog.
use std::cell::RefCell;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileTypes {
    pub title: String,
    /// The name of the one filter, such as "Images".
    pub name: String,
    /// Lower case, without the dot.
    pub extensions: Vec<&'static str>,
}

thread_local! {
    static CURRENT: RefCell<Option<FileTypes>> = const { RefCell::new(None) };
}

/// Read on the calling thread, before the dialog moves to another one.
pub fn current() -> Option<FileTypes> {
    CURRENT.with_borrow(Clone::clone)
}

/// The ending a Save dialog adds to a name typed without one: that of the suggested name.
pub fn default_extension(suggested_name: &str) -> Option<&str> {
    let extension = std::path::Path::new(suggested_name).extension()?.to_str()?;
    // The rest of a title, as in "Vol. 3", is no ending.
    (!extension.is_empty() && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then_some(extension)
}

impl FileTypes {
    pub fn offer<T>(self, open: impl FnOnce() -> T) -> T {
        CURRENT.set(Some(self));
        let opened = open();
        CURRENT.set(None);
        opened
    }

    /// Patterns for a dialog that tells upper case from lower case.
    pub fn globs(&self) -> impl Iterator<Item = String> {
        self.extensions.iter().map(|extension| {
            let either = |c: char| match c.to_ascii_uppercase() {
                upper if upper != c => format!("[{c}{upper}]"),
                _ => c.to_string(),
            };
            format!("*.{}", extension.chars().map(either).collect::<String>())
        })
    }

    /// The same as one Windows filter.
    pub fn spec(&self) -> String {
        let all: Vec<_> = self.extensions.iter().map(|e| format!("*.{e}")).collect();
        all.join(";")
    }
}

#[cfg(test)]
mod tests {
    use super::default_extension;

    #[test]
    fn a_save_dialog_adds_the_ending_of_the_suggested_name() {
        assert_eq!(default_extension("Book v1.2.pdf"), Some("pdf"));
        assert_eq!(default_extension("Книга.DjVu"), Some("DjVu"));
        for name in ["Book", ".pdf", "Vol. 3", "Book."] {
            assert_eq!(default_extension(name), None, "{name}");
        }
    }
}
