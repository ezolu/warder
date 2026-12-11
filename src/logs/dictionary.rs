//! Compresses the messages and Attributes of Logs, each on its own, so that one can be read without the
//! others. They are short, and what they share is in a dictionary that each file keeps.

use std::{borrow::Cow, io, sync::Arc};

use rusqlite::{Transaction, types::ValueRef};
use zstd::{
    bulk::{Compressor, Decompressor},
    dict::EncoderDictionary,
    zstd_safe::get_frame_content_size,
};

use crate::storage::{Error, LogFile, LogFiles};

/// For a Project without earlier Logs. A file keeps the one it was written with, so this can change. The
/// tests below make it.
const FIRST: &[u8] = include_bytes!("first.dictionary");

/// In bytes.
const LARGEST: usize = 16 * 1024;

/// Higher ones save hardly any more, and take many times the memory for each dictionary.
const LEVEL: i32 = 1;

/// How many of the latest Logs a new dictionary is made from. With fewer, the one they have is as good.
const SAMPLES: usize = 1000;

/// In bytes.
const LONGEST_SAMPLE: usize = 4 * 1024;

/// The most that the samples take together, in bytes, a hundred times the dictionary as zstd advises. It is
/// allocated once, and only what is written to takes memory, so training costs little more than zstd's own tables,
/// which are about 10 MB.
const ALL_SAMPLES: usize = 100 * LARGEST;

/// How far back to look for a file to make a dictionary from, in days.
const DAYS_BACK: i64 = 30;

/// The largest text that is compressed, in bytes. A whole batch is smaller.
const LARGEST_TEXT: u64 = 16 * 1024 * 1024;

/// What compresses the Logs of one file.
pub struct Dictionary {
    pub bytes: Arc<[u8]>,
    prepared: EncoderDictionary<'static>,
}

impl Dictionary {
    /// The one that `file` keeps or, if there is no such file yet, the one to create it with. This
    /// blocks, and takes longer if it makes a new one.
    pub fn of(files: &LogFiles, file: LogFile) -> Result<Self, Error> {
        if let Some(kept) = files.read(file, |_, kept| Ok(Self::new(kept)))? {
            return Ok(kept);
        }
        for days in 1..=DAYS_BACK {
            let day = file.day.before(days);
            let earlier = LogFile { day, ..file };
            match files.read(earlier, next) {
                Ok(Some(next)) => return Ok(Self::new(&next)),
                Ok(None) => {}
                // Those of today can do without it. Other errors may pass, and the same file must get the
                // same dictionary each time until it is created.
                Err(error) if error.is_damage() => {
                    tracing::error!(%error, project = file.project_id, %day, "a day of Logs is damaged");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Self::new(FIRST))
    }

    fn new(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.into(),
            prepared: EncoderDictionary::copy(bytes, LEVEL),
        }
    }

    /// This takes about 1 MB, so it is not kept.
    pub fn writer(&self) -> Result<Writer<'_>, Error> {
        let create = || {
            let mut compressor = Compressor::with_prepared_dictionary(&self.prepared)?;
            // Each file has only one.
            compressor.include_dictid(false)?;
            Ok(Writer(compressor))
        };
        create().map_err(Error::Compression)
    }
}

pub struct Writer<'a>(Compressor<'a>);

impl Writer<'_> {
    /// Compresses `text`, or returns `None` if it is no smaller that way.
    pub fn compress(&mut self, text: &str) -> Result<Option<Vec<u8>>, Error> {
        let compressed = self.0.compress(text.as_bytes());
        let mut compressed = compressed.map_err(Error::Compression)?;
        // It has room for more than the text.
        compressed.shrink_to_fit();
        Ok((compressed.len() < text.len()).then_some(compressed))
    }
}

/// The dictionary for the file after the one that has `logs` and `dictionary`.
fn next(logs: &Transaction<'_>, dictionary: &[u8]) -> Result<Vec<u8>, Error> {
    let mut reader = Reader::new(dictionary)?;
    let mut query =
        logs.prepare("SELECT message, attributes FROM logs ORDER BY id DESC LIMIT ?1")?;
    let mut rows = query.query([SAMPLES as i64])?;
    let (mut samples, mut sizes) = (Vec::with_capacity(ALL_SAMPLES), Vec::new());
    // Whether there were enough Logs, or else enough of them to fill the samples.
    let mut enough = false;
    let mut read = 0;
    'rows: while let Some(row) = rows.next()? {
        read += 1;
        for column in 0..2 {
            let text = reader.text(row.get_ref(column)?)?;
            let sample = &text.as_bytes()[..text.len().min(LONGEST_SAMPLE)];
            if samples.len() + sample.len() > ALL_SAMPLES {
                enough = true;
                break 'rows;
            }
            samples.extend_from_slice(sample);
            sizes.push(sample.len());
        }
    }
    if !enough && read < SAMPLES {
        return Ok(dictionary.to_owned());
    }
    // It can fail if they are all the same or have too little in them.
    let trained = zstd::dict::from_continuous(&samples, &sizes, LARGEST);
    Ok(trained.unwrap_or_else(|_| dictionary.to_owned()))
}

pub struct Reader(Decompressor<'static>);

impl Reader {
    pub fn new(dictionary: &[u8]) -> Result<Self, Error> {
        let decompressor = Decompressor::with_dictionary(dictionary);
        decompressor.map(Self).map_err(Error::Compression)
    }

    /// The text in a column that is compressed if it is a BLOB.
    pub fn text(&mut self, stored: ValueRef<'_>) -> Result<String, Error> {
        let damaged = |why: &str| Error::Compression(io::Error::other(why));
        let bytes = match stored {
            ValueRef::Text(text) => Cow::Borrowed(text),
            ValueRef::Blob(compressed) => {
                let size = get_frame_content_size(compressed).ok().flatten();
                let size = size.filter(|size| *size <= LARGEST_TEXT);
                let size = size.ok_or_else(|| damaged("the size is missing"))?;
                let text = self.0.decompress(compressed, size as usize);
                Cow::Owned(text.map_err(Error::Compression)?)
            }
            _ => return Err(damaged("there is no text")),
        };
        String::from_utf8(bytes.into_owned()).map_err(|_| damaged("the text is damaged"))
    }
}

#[cfg(test)]
mod first;
