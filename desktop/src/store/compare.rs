//! Whether a file a reader chose has the bytes an open document knows. A large file on a slow drive takes
//! long, so whoever waits can stop the read. The answer is enough to show a tab, never to replace a file.
use super::{publication::Original, witness};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// How much is read between two looks at `goes_on`: a slow drive holds an end up no longer than that.
const STEP: usize = 1 << 20;

/// `approved` is the `witness::approval` the file at `path` was chosen by. One that changes meanwhile
/// counts as different. `None` when `goes_on` ended the read.
pub(crate) fn has_bytes(
    path: &Path,
    approved: &str,
    known: &Original,
    goes_on: impl Fn() -> bool,
) -> io::Result<Option<bool>> {
    if !goes_on() {
        return Ok(None);
    }
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut same = match known {
        Original::Copy(copy) if copy.length == length => {
            let mut copy = File::open(&copy.path)?;
            let mut buffer = vec![0; STEP];
            Box::new(move |bytes: &[u8]| {
                copy.read_exact(&mut buffer[..bytes.len()])?;
                Ok(buffer[..bytes.len()] == *bytes)
            }) as Box<dyn FnMut(&[u8]) -> io::Result<bool>>
        }
        Original::Content(content) if content.starts_with(&format!("content-v2:{length}:")) => {
            let mut hasher = Some(witness::ContentHasher::default());
            let mut left = length;
            Box::new(move |bytes: &[u8]| {
                if let Some(hasher) = &mut hasher {
                    hasher.update(bytes);
                }
                left -= bytes.len() as u64;
                Ok(left > 0
                    || hasher
                        .take()
                        .is_some_and(|hasher| hasher.finish() == *content))
            })
        }
        _ => return Ok(Some(false)),
    };
    let mut buffer = vec![0; STEP];
    let mut left = length;
    while left > 0 {
        if !goes_on() {
            return Ok(None);
        }
        super::drill::point("compare-step")?;
        let want = STEP.min(usize::try_from(left).unwrap_or(STEP));
        file.read_exact(&mut buffer[..want])?;
        if !same(&buffer[..want])? {
            return Ok(Some(false));
        }
        left -= want as u64;
    }
    Ok(Some(
        witness::approval_of_file(&file)? == approved
            && witness::approval(path)?.as_deref() == Some(approved),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_file_is_known_by_its_bytes_and_the_read_can_be_stopped() {
        let dir = crate::store::testing::scratch("compare-bytes");
        let path = dir.join("book.pdf");
        let mut bytes = (0..3 * STEP + 17)
            .map(|at| (at / 7) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&path, &bytes).unwrap();
        let known = Original::Content(witness::content_of_path(&path, bytes.len() as u64).unwrap());
        let approved = witness::approval(&path).unwrap().unwrap();
        let ask = |approved: &str, steps: usize| {
            let asked = Cell::new(0);
            let goes_on = || asked.replace(asked.get() + 1) < steps;
            let found = has_bytes(&path, approved, &known, goes_on).unwrap();
            (found, asked.get())
        };
        assert_eq!(ask(&approved, usize::MAX).0, Some(true));
        assert_eq!(ask(&approved, 0), (None, 1));
        assert_eq!(ask(&approved, 2), (None, 3), "it stops between two steps");
        assert_eq!(ask("another version", usize::MAX).0, Some(false));

        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let approved = witness::approval(&path).unwrap().unwrap();
        assert_eq!(ask(&approved, usize::MAX).0, Some(false));
        std::fs::write(&path, b"short").unwrap();
        assert_eq!(ask(&approved, usize::MAX), (Some(false), 1), "not read");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
