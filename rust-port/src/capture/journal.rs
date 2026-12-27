//! Lossless append-only telemetry. Each flush is a complete gzip member, so
//! a crash can only damage the final member and earlier members stay readable.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::bufread::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde_json::Value;

use super::{CaptureError, Result, io_error};

pub const MAX_RAW_BYTES: usize = 32 * 1024 * 1024;
pub const MEMBER_INPUT_BYTES: usize = 64 * 1024;

pub fn paths(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    if !directory.exists() {
        return Ok(found);
    }
    for entry in fs::read_dir(directory).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        if path.is_file()
            && path
                .file_name()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.ends_with(".jsonl") || x.ends_with(".jsonl.gz"))
        {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

pub struct JournalLines {
    source: Box<dyn BufRead>,
    seen_line: bool,
    compressed: bool,
    ended: bool,
}

impl JournalLines {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(io_error)?;
        let compressed = path
            .file_name()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.ends_with(".gz"));
        let source: Box<dyn BufRead> = if compressed {
            Box::new(BufReader::new(MultiGzDecoder::new(BufReader::new(file))))
        } else {
            Box::new(BufReader::new(file))
        };
        Ok(Self {
            source,
            seen_line: false,
            compressed,
            ended: false,
        })
    }
}

impl Iterator for JournalLines {
    type Item = Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.ended {
            return None;
        }
        let mut line = Vec::new();
        match self.source.read_until(b'\n', &mut line) {
            Ok(0) => {
                self.ended = true;
                if self.compressed && !self.seen_line {
                    Some(Err(CaptureError::new(
                        "replay_journal_invalid",
                        "Empty gzip journal has no complete member.",
                        1,
                    )))
                } else {
                    None
                }
            }
            Ok(_) if !line.ends_with(b"\n") => {
                self.ended = true;
                Some(Err(CaptureError::new(
                    "replay_journal_invalid",
                    "Incomplete JSONL line at journal tail.",
                    1,
                )))
            }
            Ok(_) => {
                self.seen_line = true;
                Some(Ok(line))
            }
            Err(err) => {
                self.ended = true;
                Some(Err(CaptureError::new(
                    "replay_journal_invalid",
                    format!("Captured telemetry is incomplete or corrupt: {err}"),
                    1,
                )))
            }
        }
    }
}

/// A journal's bytes become durable on `sync`. The recorder invokes it every
/// two seconds, independently of event arrival.
pub struct Journal {
    directory: PathBuf,
    file: Option<BufWriter<File>>,
    pending: Vec<u8>,
    raw_bytes: usize,
    max_raw_bytes: usize,
    last_flush: Instant,
    last_sync: Instant,
    created: Vec<PathBuf>,
}

impl Journal {
    pub fn new(directory: impl Into<PathBuf>) -> Result<Self> {
        Self::with_limit(directory, MAX_RAW_BYTES)
    }

    pub fn with_limit(directory: impl Into<PathBuf>, max_raw_bytes: usize) -> Result<Self> {
        let directory = directory.into();
        fs::create_dir_all(&directory).map_err(io_error)?;
        let now = Instant::now();
        Ok(Self {
            directory,
            file: None,
            pending: Vec::new(),
            raw_bytes: 0,
            max_raw_bytes,
            last_flush: now,
            last_sync: now,
            created: Vec::new(),
        })
    }

    pub fn append(&mut self, row: &Value) -> Result<()> {
        if self.file.is_none() {
            self.open_file()?;
        }
        let mut line = serde_json::to_vec(row)
            .map_err(|e| CaptureError::new("capture_event_invalid", e.to_string(), 2))?;
        line.push(b'\n');
        self.raw_bytes += line.len();
        self.pending.extend_from_slice(&line);
        if self.pending.len() >= MEMBER_INPUT_BYTES
            || self.last_flush.elapsed() >= Duration::from_secs(1)
        {
            self.flush()?;
        }
        if self.last_sync.elapsed() >= Duration::from_secs(2) {
            self.sync()?;
        }
        if self.raw_bytes >= self.max_raw_bytes {
            self.close()?;
        }
        Ok(())
    }

    fn open_file(&mut self) -> Result<()> {
        let name = format!("{}.jsonl.gz", super::store::identifier("events"));
        let path = self.directory.join(name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io_error)?;
        self.file = Some(BufWriter::new(file));
        self.created.push(path);
        self.raw_bytes = 0;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if let Some(file) = self.file.as_mut() {
            let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
            gzip.write_all(&self.pending).map_err(io_error)?;
            let member = gzip.finish().map_err(io_error)?;
            file.write_all(&member).map_err(io_error)?;
            file.flush().map_err(io_error)?;
            self.pending.clear();
            self.last_flush = Instant::now();
        }
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.flush()?;
        if let Some(file) = self.file.as_mut() {
            file.flush().map_err(io_error)?;
            file.get_ref().sync_data().map_err(io_error)?;
            self.last_sync = Instant::now();
        }
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        self.sync()?;
        self.file = None;
        Ok(())
    }

    pub fn created_paths(&self) -> &[PathBuf] {
        &self.created
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

pub fn read_all(path: &Path) -> Result<Vec<Value>> {
    JournalLines::open(path)?
        .map(|line| {
            let line = line?;
            serde_json::from_slice(&line)
                .map_err(|e| CaptureError::new("replay_journal_invalid", e.to_string(), 1))
        })
        .collect()
}

pub fn raw_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for line in JournalLines::open(path)? {
        bytes.extend_from_slice(&line?);
    }
    Ok(bytes)
}
