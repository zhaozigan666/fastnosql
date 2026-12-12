//! On-disk format: append-only records of `[len:u32][crc32:u32][payload]`.
//!
//! Payload layout is `[op:u8][body]`. Frames make the file self-describing without
//! scanning for newlines, and the CRC lets recovery cut a torn tail at the last
//! complete record instead of trusting partial bytes.

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use crate::crc32::crc32;
use crate::error::{Error, Result};

pub const HEADER_LEN: usize = 8;
/// Guard against absurd lengths produced by reading garbage as a header.
pub const MAX_PAYLOAD: usize = 256 * 1024 * 1024;
const FLUSH_THRESHOLD: usize = 64 * 1024;

pub const OP_TABLE_DECLARE: u8 = 1;
pub const OP_TABLE_DROP: u8 = 2;
pub const OP_DOC_PUT: u8 = 3;
pub const OP_DOC_DEL: u8 = 4;
pub const OP_INDEX_DECLARE: u8 = 5;
pub const OP_INDEX_DROP: u8 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    /// fsync after every write. Survives OS crash, costs ~1 syscall per insert.
    Always,
    /// Buffer writes, fsync on flush/close and when the buffer grows past 8 MiB.
    Batch,
    /// Never fsync explicitly; the OS decides. Fastest, unsafe on power loss.
    Off,
}

impl SyncMode {
    pub fn parse(s: &str) -> Result<SyncMode> {
        match s {
            "always" | "sync" => Ok(SyncMode::Always),
            "batch" => Ok(SyncMode::Batch),
            "off" | "none" => Ok(SyncMode::Off),
            other => Err(Error::BadQuery(format!(
                "unknown sync mode {other:?} (expected always|batch|off)"
            ))),
        }
    }
}

/* ------------------------------- encoding ------------------------------- */

pub fn encode_record(payload: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(payload);
}

pub fn payload_table_declare(id: u16, name: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(7 + name.len());
    p.push(OP_TABLE_DECLARE);
    p.extend_from_slice(&id.to_le_bytes());
    p.extend_from_slice(&(name.len() as u32).to_le_bytes());
    p.extend_from_slice(name.as_bytes());
    p
}

pub fn payload_table_drop(id: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(3);
    p.push(OP_TABLE_DROP);
    p.extend_from_slice(&id.to_le_bytes());
    p
}

pub fn payload_doc_put(table: u16, id: u64, json: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(11 + json.len());
    p.push(OP_DOC_PUT);
    p.extend_from_slice(&table.to_le_bytes());
    p.extend_from_slice(&id.to_le_bytes());
    p.extend_from_slice(json);
    p
}

pub fn payload_doc_del(table: u16, id: u64) -> Vec<u8> {
    let mut p = Vec::with_capacity(11);
    p.push(OP_DOC_DEL);
    p.extend_from_slice(&table.to_le_bytes());
    p.extend_from_slice(&id.to_le_bytes());
    p
}

pub fn payload_index_declare(table: u16, path: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(7 + path.len());
    p.push(OP_INDEX_DECLARE);
    p.extend_from_slice(&table.to_le_bytes());
    p.extend_from_slice(&(path.len() as u32).to_le_bytes());
    p.extend_from_slice(path.as_bytes());
    p
}

pub fn payload_index_drop(table: u16, path: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(7 + path.len());
    p.push(OP_INDEX_DROP);
    p.extend_from_slice(&table.to_le_bytes());
    p.extend_from_slice(&(path.len() as u32).to_le_bytes());
    p.extend_from_slice(path.as_bytes());
    p
}

/* ------------------------------- decoding ------------------------------- */

#[derive(Debug)]
pub enum Payload<'a> {
    TableDeclare { id: u16, name: &'a str },
    TableDrop { id: u16 },
    DocPut { table: u16, id: u64, json: &'a [u8] },
    DocDel { table: u16, id: u64 },
    IndexDeclare { table: u16, path: &'a str },
    IndexDrop { table: u16, path: &'a str },
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    if buf.len() < n {
        return None;
    }
    let (head, tail) = buf.split_at(n);
    *buf = tail;
    Some(head)
}

fn take_u16(buf: &mut &[u8]) -> Option<u16> {
    take(buf, 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn take_u32(buf: &mut &[u8]) -> Option<u32> {
    take(buf, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn take_u64(buf: &mut &[u8]) -> Option<u64> {
    take(buf, 8).map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

fn take_str<'a>(buf: &mut &'a [u8], len: usize) -> Option<&'a str> {
    take(buf, len).and_then(|b| std::str::from_utf8(b).ok())
}

/// Validate a complete frame (`len + crc + payload`) and return its payload.
pub fn strip_frame(frame: &[u8]) -> Option<&[u8]> {
    if frame.len() < HEADER_LEN {
        return None;
    }
    let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    let expected = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
    if len + HEADER_LEN != frame.len() {
        return None;
    }
    let payload = &frame[HEADER_LEN..];
    (crc32(payload) == expected).then_some(payload)
}

pub fn decode_payload(payload: &[u8]) -> Option<Payload<'_>> {    let mut rest = payload;
    let op = *take(&mut rest, 1)?.first()?;
    match op {
        OP_TABLE_DECLARE => {
            let id = take_u16(&mut rest)?;
            let len = take_u32(&mut rest)? as usize;
            Some(Payload::TableDeclare { id, name: take_str(&mut rest, len)? })
        }
        OP_TABLE_DROP => Some(Payload::TableDrop { id: take_u16(&mut rest)? }),
        OP_DOC_PUT => {
            let table = take_u16(&mut rest)?;
            let id = take_u64(&mut rest)?;
            Some(Payload::DocPut { table, id, json: rest })
        }
        OP_DOC_DEL => {
            let table = take_u16(&mut rest)?;
            let id = take_u64(&mut rest)?;
            Some(Payload::DocDel { table, id })
        }
        OP_INDEX_DECLARE => {
            let table = take_u16(&mut rest)?;
            let len = take_u32(&mut rest)? as usize;
            Some(Payload::IndexDeclare { table, path: take_str(&mut rest, len)? })
        }
        OP_INDEX_DROP => {
            let table = take_u16(&mut rest)?;
            let len = take_u32(&mut rest)? as usize;
            Some(Payload::IndexDrop { table, path: take_str(&mut rest, len)? })
        }
        _ => None,
    }
}

/* -------------------------------- reading ------------------------------- */

pub struct Record {
    /// Full payload including the leading op byte, ready for [`decode_payload`].
    pub payload: Vec<u8>,
}

pub enum Step {
    Record(Record),
    /// Clean end of file.
    End,
    /// Incomplete or CRC-invalid tail; everything from `offset` on is unusable.
    Truncated,
}

pub struct Replayer {
    reader: BufReader<File>,
    offset: u64,
}

impl Replayer {
    pub fn open(path: &Path) -> Result<Option<Replayer>> {
        match File::open(path) {
            Ok(f) => Ok(Some(Replayer {
                reader: BufReader::with_capacity(256 * 1024, f),
                offset: 0,
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Byte offset of the first byte of the next unread record.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn next_record(&mut self) -> Result<Step> {
        let mut header = [0u8; HEADER_LEN];
        match read_up_to(&mut self.reader, &mut header)? {
            0 => return Ok(Step::End),
            n if n < HEADER_LEN => return Ok(Step::Truncated),
            _ => {}
        }
        let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let expected_crc = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        if len == 0 || len > MAX_PAYLOAD {
            return Ok(Step::Truncated);
        }
        let mut payload = vec![0u8; len];
        if read_up_to(&mut self.reader, &mut payload)? < len {
            return Ok(Step::Truncated);
        }
        if crc32(&payload) != expected_crc {
            return Ok(Step::Truncated);
        }
        self.offset += (HEADER_LEN + len) as u64;
        Ok(Step::Record(Record { payload }))
    }
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/* -------------------------------- writing ------------------------------- */

pub struct LogWriter {
    file: File,
    buf: Vec<u8>,
    sync: SyncMode,
    flushed_len: u64,
    /// Bytes written since the last fsync. Batching fsync by volume keeps the
    /// durability window bounded without paying one fsync per small write.
    unsynced: u64,
    /// Bytes were written since the last fsync; avoids a redundant fsync when
    /// `flush` is called repeatedly with nothing new to persist.
    dirty: bool,
}

const BATCH_FSYNC_BYTES: u64 = 8 * 1024 * 1024;

impl LogWriter {
    pub fn open_append(path: &Path, sync: SyncMode, start_len: u64) -> Result<LogWriter> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(LogWriter {
            file,
            buf: Vec::with_capacity(FLUSH_THRESHOLD),
            sync,
            flushed_len: start_len,
            unsynced: 0,
            dirty: false,
        })
    }

    pub fn append(&mut self, payload: &[u8]) -> Result<()> {
        encode_record(payload, &mut self.buf);
        if self.buf.len() >= FLUSH_THRESHOLD {
            self.write_buf()?;
        }
        self.maybe_sync()?;
        Ok(())
    }

    pub fn append_all(&mut self, payloads: &[Vec<u8>]) -> Result<()> {
        for p in payloads {
            encode_record(p, &mut self.buf);
        }
        if self.buf.len() >= FLUSH_THRESHOLD || self.sync == SyncMode::Always {
            self.write_buf()?;
        }
        self.maybe_sync()?;
        Ok(())
    }

    fn maybe_sync(&mut self) -> Result<()> {
        match self.sync {
            SyncMode::Always => self.fsync(),
            SyncMode::Batch if self.unsynced >= BATCH_FSYNC_BYTES => self.fsync(),
            _ => Ok(()),
        }
    }

    fn write_buf(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        self.file.write_all(&self.buf)?;
        let written = self.buf.len() as u64;
        self.flushed_len += written;
        self.unsynced += written;
        self.buf.clear();
        self.dirty = true;
        Ok(())
    }

    /// Push buffered bytes to the kernel without fsync. Disk mode needs this so a
    /// freshly written record is readable through the read handle immediately.
    pub fn publish(&mut self) -> Result<()> {
        self.write_buf()
    }

    /// Push buffered bytes to the kernel; fsync when the mode asks for durability.
    pub fn flush(&mut self) -> Result<()> {
        self.write_buf()?;
        if self.sync != SyncMode::Off && self.dirty {
            self.file.sync_all()?;
            self.dirty = false;
            self.unsynced = 0;
        }
        Ok(())
    }

    pub fn fsync(&mut self) -> Result<()> {
        self.write_buf()?;
        self.file.sync_all()?;
        self.dirty = false;
        self.unsynced = 0;
        Ok(())
    }

    /// Size of the file as far as this writer has written it.
    pub fn len(&self) -> u64 {
        self.flushed_len + self.buf.len() as u64
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
