use super::*;
use crate::store::{
    drill::testing::{clear, on, take_read},
    manifest::{HistoryRevision, Manifest, Revision},
    testing::scratch,
};

fn chain(dir: &Path, lengths: &[u64]) -> Manifest {
    let mut manifest = Manifest::new("pdf".into(), None);
    for (index, &length) in lengths.iter().enumerate() {
        let mut revision = Revision::new(index as u64 + 1, "one.pdf".into(), length);
        revision.witness = Some(witness::content_of_path(&dir.join("one.pdf"), length).unwrap());
        if index == 0 {
            manifest.current = Some(revision);
        } else {
            manifest.history.push(HistoryRevision::File(revision));
        }
    }
    manifest
}

#[test]
fn reads_each_private_file_once_through_its_longest_witness() {
    let dir = scratch("revision-prefixes");
    let path = dir.join("one.pdf");
    fs::write(&path, vec![37; 70_000]).unwrap();
    let mut m = chain(&dir, &[65_535, 65_537, 65_536, 65_535]);
    fs::write(dir.join("two.pdf"), vec![42; 65_537]).unwrap();
    let mut other = Revision::new(5, "two.pdf".into(), 65_537);
    other.witness = Some(witness::content_of_path(&dir.join("two.pdf"), other.length).unwrap());
    m.history.push(HistoryRevision::File(other));
    m.history.push(HistoryRevision::File(Revision::new(
        6,
        "one.pdf".into(),
        69_000,
    )));
    take_read();
    revisions(&dir, &m).unwrap();
    assert_eq!(take_read(), 2 * 65_537);

    for index in [0, 2, 3] {
        let mut bad = m.clone();
        bad.history[index].as_file_mut().unwrap().witness = Some("content-v2:1:bad".into());
        assert_eq!(
            revisions(&dir, &bad).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    let mut bad = m.clone();
    bad.current.as_mut().unwrap().witness = Some("content-v2:65535:bad".into());
    assert_eq!(
        revisions(&dir, &bad).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );

    on("whole-read", || Err(io::ErrorKind::Interrupted.into()));
    assert_eq!(
        revisions(&dir, &m).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    clear();
    let truncate = path.clone();
    on("whole-read", move || {
        fs::OpenOptions::new()
            .write(true)
            .open(&truncate)?
            .set_len(65_536)
    });
    assert_eq!(
        revisions(&dir, &m).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    clear();
    for length in [65_536, 68_999] {
        fs::write(&path, vec![37; length]).unwrap();
        assert_eq!(
            revisions(&dir, &m).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn generated_chains_agree_with_independent_prefix_reads() {
    let dir = scratch("revision-chains");
    let path = dir.join("one.pdf");
    let mut seed = 17_u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed
    };
    let data: Vec<_> = (0..150_000).map(|_| (next() >> 24) as u8).collect();
    for _ in 0..16 {
        fs::write(&path, &data).unwrap();
        let lengths: Vec<_> = (0..7).map(|_| u64::from(next() % 150_000)).collect();
        let m = chain(&dir, &lengths);
        revisions(&dir, &m).unwrap();
        let mut changed = data.clone();
        changed[next() as usize % data.len()] ^= 1;
        fs::write(&path, changed).unwrap();
        let old = m
            .current
            .iter()
            .chain(m.history.iter().filter_map(HistoryRevision::as_file))
            .all(|r| {
                witness::content_of_path(&path, r.length).unwrap() == *r.witness.as_ref().unwrap()
            });
        assert_eq!(revisions(&dir, &m).is_ok(), old);
    }
    fs::remove_dir_all(dir).unwrap();
}
