//! DjVu documents in a view session (M06). The UI decides which siblings an
//! indirect document may read: every component its index names must be a
//! plain file name that resolves, after links, inside the index's own folder,
//! as `resolveDjvuIndirectComponents` requires in the Electron app. A sibling
//! that is absent is not granted, and the engine refuses its page alone.
use crate::{
    engine::{ComponentGrant, DjvuDocument, Error, Reply},
    session::Session,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Whether the window opens `path` as DjVu. The UI reads no document bytes
/// (D09), so it goes by the name; the engine checks the content.
pub fn is_djvu(path: &Path) -> bool {
    let extension = crate::application::extension(path);
    extension.eq_ignore_ascii_case("djvu") || extension.eq_ignore_ascii_case("djv")
}

/// Grants for the components an indirect index names, in index order.
pub fn grants(
    index: &Path,
    names: impl IntoIterator<Item = String>,
) -> Result<Vec<ComponentGrant>, Error> {
    let outside = || {
        Error::new(
            "component",
            "the indirect DjVu names a component outside its folder",
        )
    };
    let index = fs::canonicalize(index)?;
    let folder = index.parent().ok_or_else(outside)?;
    let mut seen = BTreeSet::new();
    let mut grants = Vec::new();
    for name in names {
        let plain = Path::new(&name)
            .file_name()
            .is_some_and(|file| file == name.as_str())
            && !name.contains(['/', '\\'])
            && name != "."
            && name != "..";
        if !plain {
            return Err(outside());
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        let path = match fs::canonicalize(folder.join(&name)) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if path.parent() != Some(folder) {
            return Err(outside());
        }
        grants.push(ComponentGrant { name, path });
    }
    Ok(grants)
}

/// The component names in a `doc-info` reply of `djvu-read`.
fn component_names(data: &Value) -> Result<Vec<String>, Error> {
    let files = data["value"]["files"]
        .as_array()
        .ok_or_else(|| Error::new("protocol", "a doc-info reply without files"))?;
    Ok(files
        .iter()
        .filter_map(|file| {
            [&file["id"], &file["name"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect())
}

/// The next reply that answers a request.
pub fn answer(session: &mut Session, timeout: Duration) -> Result<Reply, Error> {
    match session.next(timeout) {
        None => Err(Error::new("timeout", "no reply from the view process")),
        Some(Ok(Reply::Failed { error, .. }) | Err(error)) => Err(error),
        Some(Ok(reply)) => Ok(reply),
    }
}

fn opened(session: &mut Session, timeout: Duration) -> Result<DjvuDocument, Error> {
    match answer(session, timeout)? {
        Reply::DjvuOpened(document) => Ok(document),
        reply => Err(Error::new(
            "protocol",
            format!("expected an opened DjVu document, got {reply:?}"),
        )),
    }
}

/// A DjVu document open in a view session, with the siblings it may read.
pub struct Opened {
    pub session: Session,
    pub document: DjvuDocument,
    pub grants: Vec<ComponentGrant>,
}

/// Opens a DjVu document. An indirect one is opened again with grants for
/// the siblings its index names.
pub fn open(path: PathBuf, revision: String, timeout: Duration) -> Result<Opened, Error> {
    let mut session = Session::open(path.clone(), revision)?;
    let document = opened(&mut session, timeout)?;
    if document.doc_type != "indirect" {
        return Ok(Opened {
            session,
            document,
            grants: Vec::new(),
        });
    }
    session.read_djvu(0, json!({"op": "doc-info"}))?;
    let Reply::Data {
        data: Some(data), ..
    } = answer(&mut session, timeout)?
    else {
        return Err(Error::new("protocol", "expected DjVu doc-info"));
    };
    let grants = grants(&path, component_names(&data)?)?;
    session.grant(grants.clone())?;
    let document = opened(&mut session, timeout)?;
    Ok(Opened {
        session,
        document,
        grants,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "evb-viewer-next-djvu-{name}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"AT&TFORM").unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn grants_present_siblings_in_index_order() {
        let folder = Folder::new("grants");
        let index = folder.file("index.djvu");
        let high = folder.file("high-dpi.djvu");
        let low = folder.file("low-dpi.djvu");
        let granted = grants(
            &index,
            names(&["low-dpi.djvu", "high-dpi.djvu", "low-dpi.djvu", "gone.djvu"]),
        )
        .unwrap();
        let expected =
            [("low-dpi.djvu", low), ("high-dpi.djvu", high)].map(|(name, path)| ComponentGrant {
                name: name.into(),
                path: fs::canonicalize(path).unwrap(),
            });
        assert_eq!(granted, expected);
    }

    #[test]
    fn refuses_a_component_outside_the_folder() {
        let folder = Folder::new("outside");
        let index = folder.file("index.djvu");
        for name in [
            "../index.djvu",
            "sub/page.djvu",
            "sub\\page.djvu",
            "..",
            ".",
            "",
        ] {
            let error = grants(&index, names(&[name])).unwrap_err();
            assert_eq!(error.code, "component", "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_link_that_leaves_the_folder() {
        let folder = Folder::new("link");
        let other = Folder::new("link-target");
        let index = folder.file("index.djvu");
        let target = other.file("page.djvu");
        std::os::unix::fs::symlink(target, folder.0.join("page.djvu")).unwrap();
        let error = grants(&index, names(&["page.djvu"])).unwrap_err();
        assert_eq!(error.code, "component");
    }

    #[test]
    fn reads_component_names_from_doc_info() {
        let data = json!({"op": "doc-info", "value": {"files": [
            {"id": "p1.djvu", "name": "x"}, {"id": "", "name": "p2.djvu"}, {"id": ""},
        ]}});
        assert_eq!(
            component_names(&data).unwrap(),
            names(&["p1.djvu", "p2.djvu"])
        );
        assert!(component_names(&json!({})).is_err());
    }

    #[test]
    fn opens_djvu_by_name() {
        assert!(is_djvu(Path::new("a/Book.DJVU")));
        assert!(is_djvu(Path::new("b.djv")));
        assert!(is_djvu(Path::new("edge.djvu\u{a0}")));
        assert!(is_djvu(Path::new("c.DjV   ")));
        assert!(!is_djvu(Path::new("book.djvu .pdf")));
        assert!(!is_djvu(Path::new("c.pdf")));
        assert!(!is_djvu(Path::new("djvu")));
    }
}
