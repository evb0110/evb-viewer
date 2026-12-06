#![allow(dead_code)]

use evb_native_support::{output::AtomicOutput, NativeErrorEnvelope};
pub use evb_pdf_page_ops::FileOperation as Op;
use evb_pdf_page_ops::{FileRequest, FileRequestIo, FileRequestRunner, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Clone)]
struct TestIo(Rc<Files>);
struct Files {
    inputs: Vec<RefCell<File>>,
    input_path: PathBuf,
    output_path: Option<PathBuf>,
    stage: RefCell<Option<AtomicOutput>>,
}

impl FileRequestIo for TestIo {
    fn source_len(&self, index: u32) -> io::Result<u64> {
        Ok(self.0.inputs[index as usize].borrow().metadata()?.len())
    }

    fn source_read(&self, index: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut file = self.0.inputs[index as usize].borrow_mut();
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buffer)
    }

    fn source_copy(&self, _: u32, _: u64, _: u64, _: u64) -> io::Result<bool> {
        Ok(false)
    }

    fn sink_write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut stage = self.0.stage.borrow_mut();
        if stage.is_none() {
            let path = self
                .0
                .output_path
                .as_ref()
                .ok_or_else(|| io::Error::other("No sink"))?;
            let mut output = AtomicOutput::create(path)?;
            if offset > 0 && !output.seed_from_path(&self.0.input_path)? {
                let mut file = File::open(&self.0.input_path)?;
                io::copy(&mut file, output.file_mut()?)?;
            }
            *stage = Some(output);
        }
        let file = stage.as_mut().unwrap().file_mut()?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(bytes)
    }

    fn sink_read(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        let mut stage = self.0.stage.borrow_mut();
        let file = stage
            .as_mut()
            .ok_or_else(|| io::Error::other("No stage"))?
            .file_mut()?;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(bytes)
    }
}

pub(crate) fn execute(
    operation: Op,
    sources: &[&Path],
    output: Option<&Path>,
    after_page: u32,
    pages: &[u32],
    payload: &[u8],
) -> Result<Vec<u8>> {
    let host = TestIo(Rc::new(Files {
        inputs: sources
            .iter()
            .map(|path| File::open(path).map(RefCell::new))
            .collect::<io::Result<_>>()?,
        input_path: sources[0].to_path_buf(),
        output_path: output.map(Path::to_path_buf),
        stage: RefCell::new(None),
    }));
    let runner = FileRequestRunner::new(host.clone());
    let reply = runner.execute(FileRequest {
        operation,
        source_count: sources.len().try_into()?,
        after_page,
        pages,
        payload,
    })?;
    if matches!(
        operation,
        Op::DeletePages | Op::ExtractPages | Op::ReorderPages | Op::InsertPages | Op::MergePages
    ) {
        runner.execute(FileRequest {
            operation: Op::VerifyWritten,
            source_count: 0,
            after_page: 0,
            pages: &[],
            payload: &[],
        })?;
    }
    if let Some(stage) = host.0.stage.take() {
        stage.publish()?;
    }
    let kind = u32::from_le_bytes(reply[..4].try_into()?);
    let header = match kind {
        3 => 8,
        5 => 8,
        11 => 16,
        _ => return Err(format!("Unexpected file response kind {kind}").into()),
    };
    Ok(reply[header..].to_vec())
}

pub(crate) fn run(
    operation: Op,
    sources: &[&Path],
    output: Option<&Path>,
    after_page: u32,
    pages: &[u32],
    payload: &[u8],
) -> Reply {
    Reply::from(execute(
        operation, sources, output, after_page, pages, payload,
    ))
}

#[derive(Clone)]
pub(crate) struct Reply {
    pub data: Vec<u8>,
    pub error: Vec<u8>,
}

impl Reply {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

impl From<Result<Vec<u8>>> for Reply {
    fn from(result: Result<Vec<u8>>) -> Self {
        match result {
            Ok(data) => Self {
                data,
                error: Vec::new(),
            },
            Err(error) => Self {
                data: Vec::new(),
                error: serde_json::to_vec(&NativeErrorEnvelope::from_error(error.as_ref()))
                    .unwrap(),
            },
        }
    }
}

pub(crate) fn payload(path: impl AsRef<Path>) -> Vec<u8> {
    fs::read(path).unwrap()
}

pub(crate) fn mutations(
    input: &Path,
    output: &Path,
    path: &Path,
    modified_at: &str,
    appearance_source: Option<&Path>,
) -> Reply {
    let payload = mutation_payload(path, modified_at);
    let mut sources = vec![input];
    sources.extend(appearance_source);
    run(Op::SaveMutations, &sources, Some(output), 0, &[], &payload)
}

pub(crate) fn reported_mutations(
    input: &Path,
    output: &Path,
    path: &Path,
    modified_at: &str,
) -> Reply {
    run(
        Op::SaveMutationsReported,
        &[input],
        Some(output),
        0,
        &[],
        &mutation_payload(path, modified_at),
    )
}

pub(crate) fn mutation_payload(path: &Path, modified_at: &str) -> Vec<u8> {
    // Insert the timestamp into the existing wire object while preserving the
    // raw mutation JSON, including duplicate keys and over-limit payloads.
    let bytes = payload(path);
    let trimmed = bytes.iter().position(|byte| !byte.is_ascii_whitespace());
    if let Some(start) = trimmed.filter(|&start| bytes[start] == b'{') {
        let tail = &bytes[start + 1..];
        let comma = if tail.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'}') {
            ""
        } else {
            ","
        };
        let prefix = format!("{{\"modifiedAt\":{}{comma}", json!(modified_at));
        [prefix.as_bytes(), tail].concat()
    } else {
        bytes
    }
}

pub(crate) fn attached_instructions(
    operation: Op,
    input: &Path,
    output: &Path,
    instructions: &Path,
    key: &str,
    flags: u32,
) -> Reply {
    let mut instructions: Value = serde_json::from_slice(&payload(instructions)).unwrap();
    let paths = instructions["pages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .map(|(index, page)| {
            let path = PathBuf::from(page[key].as_str().unwrap());
            page[key] = json!(index);
            path
        })
        .collect::<Vec<_>>();
    let sources = std::iter::once(input)
        .chain(paths.iter().map(PathBuf::as_path))
        .collect::<Vec<_>>();
    run(
        operation,
        &sources,
        Some(output),
        flags,
        &[],
        &serde_json::to_vec(&instructions).unwrap(),
    )
}

pub(crate) fn pages(path: impl AsRef<Path>) -> Vec<u32> {
    parse_pages(&fs::read_to_string(path).unwrap())
}

pub(crate) fn parse_pages(text: &str) -> Vec<u32> {
    text.lines()
        .flat_map(|line| {
            let line = line.trim();
            let (first, last) = line.split_once('-').unwrap_or((line, line));
            let first = first.parse::<u32>().unwrap_or(0);
            let last = last.parse::<u32>().unwrap_or(0);
            first..=last
        })
        .collect()
}
