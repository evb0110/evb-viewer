//! A child of scripts/release/roundtrip. No production entry point or profile override.
use crate::store::{Store, drill, fsio};
use serde_json::Value;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

#[path = "reader.rs"]
mod reader;
#[path = "work.rs"]
mod work;
#[path = "writer.rs"]
mod writer;

struct Sandbox {
    root: PathBuf,
    user: PathBuf,
    external: PathBuf,
    store: Store,
}

impl Sandbox {
    fn from_parent(operation: &str) -> Self {
        let root = PathBuf::from(env::var_os("RT_ROOT").expect("use the round-trip controller"));
        assert!(root.is_absolute() && root.components().any(|part| part.as_os_str() == ".devkit"));
        assert!(!root.components().any(|part| part == Component::ParentDir));
        assert_eq!(
            root.file_name().unwrap(),
            match operation {
                "read" => "clone",
                "write" => "fixture",
                _ => panic!("unknown operation"),
            }
        );
        let external = root.join("external");
        let user = root.join("profile/userData");
        let store_root = root.join("profile/state/evb-viewer-roundtrip/document-store");
        assert_eq!(env::var_os("RT_EXTERNAL").unwrap(), external);
        assert_eq!(env::var_os("RT_USER_DATA").unwrap(), user);
        for path in [&user, &external, &store_root] {
            fsio::assert_no_symlink(path).unwrap();
        }
        assert!(user.is_dir() && external.is_dir());
        if operation == "write" {
            assert!(!store_root.try_exists().unwrap());
            assert!(fs::read_dir(&user).unwrap().next().is_none());
        }
        Self {
            root,
            user,
            external,
            store: Store::open(&store_root).unwrap(),
        }
    }

    fn path(&self, absolute: &str) -> String {
        let path = Path::new(absolute);
        let relative = path
            .strip_prefix(&self.external)
            .expect("external reference escaped the sandbox");
        assert!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
                && relative.file_name().is_some()
        );
        fsio::assert_no_symlink(path).unwrap();
        path.strip_prefix(&self.root)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/")
    }
}

fn json_file(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn emit(result: Value) {
    let mut out = io::stdout().lock();
    writeln!(out, "\nROUNDTRIP-RESULT {result}").unwrap();
    out.flush().unwrap();
}

#[test]
#[ignore = "private child launched and interrupted by scripts/release/roundtrip"]
fn adapter() {
    let operation = env::var("RT_OPERATION").expect("use the round-trip controller");
    let case = env::var("RT_CASE").unwrap();
    let sandbox = Sandbox::from_parent(&operation);
    // No call sets the change time of a file, so the clock moves on instead.
    if sandbox.root.join("late").is_file() {
        drill::testing::let_time_pass();
    }
    match operation.as_str() {
        "write" => writer::write(&sandbox, &case),
        "read" => emit(reader::observe(&sandbox, &case)),
        _ => unreachable!(),
    }
}
