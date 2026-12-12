//! Database handle: in-memory document tables backed by an append-only log.
//!
//! Concurrency model (deliberate, also documented in README):
//! - one writer at a time, many concurrent readers (`RwLock`)
//! - a sibling `.lock` file keeps a second *process* out
//! - every mutation reaches the log before the in-memory state changes, so a
//!   failed write never leaves memory ahead of disk

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::Value as Json;

use crate::error::{Error, Result};
use crate::index::SortedIndex;
use crate::lockfile::FileLock;
use crate::logio::{self, LogWriter, Payload, Replayer, Step, SyncMode};
use crate::query::{self, Node};
use crate::value::{Interner, Obj, Value};

/// Below this many superseded records a rewrite costs more than it reclaims.
const COMPACT_MIN_DEAD: u64 = 4096;

#[derive(Debug, Clone)]
pub enum UpdateTarget {
    All,
    Query(Json),
    Ids(Vec<u64>),
}

#[derive(Debug, Clone)]
pub struct Stats {
    pub tables: usize,
    pub documents: usize,
    pub log_bytes: u64,
    pub sync: SyncMode,
}

#[derive(Debug, Clone)]
pub struct TableInfo {
    pub name: String,
    pub documents: usize,
    pub next_id: u64,
    pub indexes: Vec<String>,
}

/// Where documents live between writes.
///
/// `Memory` keeps every document decoded in RAM (fastest queries, ~600 B/doc).
/// `Disk` keeps only `id -> (offset, len)` plus a bounded cache, so the resident
/// cost drops to ~40 B/doc and queries decode on demand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageMode {
    Memory,
    Disk,
}

impl StorageMode {
    pub fn parse(text: &str) -> Result<StorageMode> {
        match text {
            "memory" => Ok(StorageMode::Memory),
            "disk" => Ok(StorageMode::Disk),
            other => Err(Error::BadQuery(format!(
                "unknown storage mode {other:?} (expected memory|disk)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            StorageMode::Memory => "memory",
            StorageMode::Disk => "disk",
        }
    }
}

/// Location of one record inside the log file.
#[derive(Clone, Copy, Debug)]
struct DocLoc {
    offset: u64,
    len: u32,
}

/// Bounded, approximate-LRU document cache for disk mode.
///
/// `order` may hold stale ids; eviction scans past them, which keeps `get`/`put`
/// O(1) without a linked list, at the cost of up to 2x capacity of slack.
///
/// A read-ahead window sits underneath: sequential scans touch consecutive
/// offsets, so one buffered read serves hundreds of records instead of one
/// syscall per document.
struct DocCache {
    capacity: usize,
    map: HashMap<u64, Arc<Value>>,
    order: std::collections::VecDeque<u64>,
    window: Vec<u8>,
    window_start: u64,
}

const READ_AHEAD_BYTES: usize = 256 * 1024;

impl DocCache {
    fn new(capacity: usize) -> DocCache {
        DocCache {
            capacity: capacity.max(1),
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
            window: Vec::new(),
            window_start: 0,
        }
    }

    fn get(&mut self, id: u64) -> Option<Arc<Value>> {
        let hit = self.map.get(&id).cloned();
        if hit.is_some() {
            self.order.push_back(id);
        }
        hit
    }

    fn put(&mut self, id: u64, doc: Arc<Value>) {
        self.map.insert(id, doc);
        self.order.push_back(id);
        while self.map.len() > self.capacity {
            match self.order.pop_front() {
                Some(oldest) => {
                    if !self.order.contains(&oldest) {
                        self.map.remove(&oldest);
                    }
                }
                None => break,
            }
        }
    }

    fn remove(&mut self, id: u64) {
        self.map.remove(&id);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.window.clear();
        self.window_start = 0;
    }

    /// Decode one record, reading through the window. `None` means the record is
    /// unreadable (corrupt or truncated); the caller treats the document as gone.
    fn load(&mut self, reader: &File, loc: DocLoc) -> Option<Arc<Value>> {
        let need = loc.len as usize;
        let start = loc.offset;
        let end = start.checked_add(need as u64)?;
        let in_window =
            start >= self.window_start && end <= self.window_start + self.window.len() as u64;
        if !in_window {
            // Read ahead only when the caller keeps walking forward; a random
            // single-document lookup must not pull in 256 KiB.
            let sequential = start == self.window_start + self.window.len() as u64;
            let size = if sequential {
                READ_AHEAD_BYTES.max(need)
            } else {
                need
            };
            let mut buffer = vec![0u8; size];
            let filled = read_up_to_at(reader, &mut buffer, start).ok()?;
            buffer.truncate(filled);
            self.window = buffer;
            self.window_start = start;
        }
        let offset = (start - self.window_start) as usize;
        let frame = self.window.get(offset..offset + need)?;
        decode_frame(frame)
    }
}

fn decode_frame(frame: &[u8]) -> Option<Arc<Value>> {
    let payload = logio::strip_frame(frame)?;
    match logio::decode_payload(payload) {
        Some(Payload::DocPut { json, .. }) => {
            let parsed: Json = serde_json::from_slice(json).ok()?;
            Some(Arc::new(Value::from_json_standalone(&parsed)))
        }
        _ => None,
    }
}

enum Store {
    Memory(BTreeMap<u64, Arc<Value>>),
    Disk {
        locs: BTreeMap<u64, DocLoc>,
        cache: Mutex<DocCache>,
    },
}

struct Table {
    name: String,
    store: Store,
    next_id: u64,
    indexes: HashMap<String, SortedIndex>,
    dead_records: u64,
}

impl Table {
    fn new(name: String, mode: StorageMode) -> Table {
        Table {
            name,
            store: match mode {
                StorageMode::Memory => Store::Memory(BTreeMap::new()),
                StorageMode::Disk => Store::Disk {
                    locs: BTreeMap::new(),
                    cache: Mutex::new(DocCache::new(1024)),
                },
            },
            next_id: 1,
            indexes: HashMap::new(),
            dead_records: 0,
        }
    }

    fn mode(&self) -> StorageMode {
        match self.store {
            Store::Memory(_) => StorageMode::Memory,
            Store::Disk { .. } => StorageMode::Disk,
        }
    }

    fn len(&self) -> usize {
        match &self.store {
            Store::Memory(docs) => docs.len(),
            Store::Disk { locs, .. } => locs.len(),
        }
    }

    fn ids(&self) -> Vec<u64> {
        match &self.store {
            Store::Memory(docs) => docs.keys().copied().collect(),
            Store::Disk { locs, .. } => locs.keys().copied().collect(),
        }
    }

    fn contains(&self, id: u64) -> bool {
        match &self.store {
            Store::Memory(docs) => docs.contains_key(&id),
            Store::Disk { locs, .. } => locs.contains_key(&id),
        }
    }

    /// Memory mode clones an `Arc`; disk mode returns a cached copy or decodes
    /// from the log. `reader` is `None` only while the log is being rewritten.
    fn get(&self, id: u64, reader: Option<&File>) -> Option<Arc<Value>> {
        match &self.store {
            Store::Memory(docs) => docs.get(&id).cloned(),
            Store::Disk { locs, cache } => {
                let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(hit) = cache.get(id) {
                    return Some(hit);
                }
                let loc = *locs.get(&id)?;
                let reader = reader?;
                let decoded = match cache.load(reader, loc) {
                    Some(doc) => doc,
                    // A record that fails validation here means on-disk corruption;
                    // the document is skipped rather than taking the query down.
                    None => {
                        eprintln!("fastnosql: cannot decode record at {}", loc.offset);
                        return None;
                    }
                };
                cache.put(id, decoded.clone());
                Some(decoded)
            }
        }
    }

    /// Store a document already written to the log at `loc` (disk mode) or just
    /// in memory.
    fn put(&mut self, id: u64, doc: Arc<Value>, loc: Option<DocLoc>) {
        match &mut self.store {
            Store::Memory(docs) => {
                docs.insert(id, doc);
            }
            Store::Disk { locs, cache } => {
                if let Some(loc) = loc {
                    locs.insert(id, loc);
                }
                cache
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(id, doc);
            }
        }
        if id >= self.next_id {
            self.next_id = id + 1;
        }
    }

    fn remove(&mut self, id: u64) {
        match &mut self.store {
            Store::Memory(docs) => {
                docs.remove(&id);
            }
            Store::Disk { locs, cache } => {
                locs.remove(&id);
                cache
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(id);
            }
        }
    }

    /// Disk-mode replay: remember where the record lives without decoding it.
    fn put_loc(&mut self, id: u64, loc: DocLoc) {
        if let Store::Disk { locs, .. } = &mut self.store {
            locs.insert(id, loc);
        }
        if id >= self.next_id {
            self.next_id = id + 1;
        }
    }

    fn clear(&mut self) {
        match &mut self.store {
            Store::Memory(docs) => docs.clear(),
            Store::Disk { locs, cache } => {
                locs.clear();
                cache
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            }
        }
    }

    /// Every live document; used by index rebuild and compaction, so it does
    /// materialise the whole table regardless of mode.
    fn all_pairs(&self, reader: Option<&File>) -> Vec<(u64, Arc<Value>)> {
        self.ids()
            .into_iter()
            .filter_map(|id| self.get(id, reader).map(|doc| (id, doc)))
            .collect()
    }
}

struct State {
    tables: BTreeMap<u16, Table>,
    by_name: HashMap<String, u16>,
    next_table_id: u16,
    log: Option<LogWriter>,
    /// Read handle used to decode records in disk mode. Dropped while the log is
    /// rewritten, because Windows refuses to rename over an open file.
    reader: Option<Arc<File>>,
    mode: StorageMode,
}

impl State {
    fn append(&mut self, payloads: &[Vec<u8>]) -> Result<()> {
        let log = self
            .log
            .as_mut()
            .ok_or_else(|| Error::Corrupt("log writer is closed".into()))?;
        log.append_all(payloads)?;
        if self.mode == StorageMode::Disk {
            // Records must be on disk before a read handle can decode them.
            log.publish()?;
        }
        Ok(())
    }

    fn table_id(&self, name: &str) -> Result<u16> {
        self.by_name
            .get(name)
            .copied()
            .ok_or_else(|| Error::NoTable(name.to_string()))
    }

    fn reader(&self) -> Option<&File> {
        self.reader.as_deref()
    }

    fn log_len(&self) -> Result<u64> {
        Ok(self
            .log
            .as_ref()
            .ok_or_else(|| Error::Corrupt("log writer is closed".into()))?
            .len())
    }
}

pub struct Database {
    path: PathBuf,
    state: RwLock<State>,
    sync: SyncMode,
    max_docs: Option<usize>,
    mode: StorageMode,
    /// Shared field-name vocabulary. Taken only while converting incoming
    /// documents, never while holding the state lock.
    interner: RwLock<Interner>,
    _lock: FileLock,
}

impl Database {
    pub fn open<P: AsRef<Path>>(path: P, sync: SyncMode) -> Result<Database> {
        Database::open_with(path, sync, None)
    }

    /// `max_docs` caps the total number of documents across tables. Writes beyond
    /// it fail with [`Error::Capacity`] instead of letting the process grow until
    /// the OS kills it.
    pub fn open_with<P: AsRef<Path>>(
        path: P,
        sync: SyncMode,
        max_docs: Option<usize>,
    ) -> Result<Database> {
        Database::open_mode(path, sync, max_docs, StorageMode::Memory)
    }

    /// Open with an explicit [`StorageMode`].
    pub fn open_mode<P: AsRef<Path>>(
        path: P,
        sync: SyncMode,
        max_docs: Option<usize>,
        mode: StorageMode,
    ) -> Result<Database> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let lock = FileLock::acquire(&sibling(&path, ".lock"))?;

        let mut tables: BTreeMap<u16, Table> = BTreeMap::new();
        let mut by_name: HashMap<String, u16> = HashMap::new();
        let mut next_table_id: u16 = 1;
        let mut declared_indexes: Vec<(u16, String)> = Vec::new();
        let mut valid_len: u64 = 0;
        let mut vocab = Interner::new();

        if let Some(mut replayer) = Replayer::open(&path)? {
            loop {
                match replayer.next_record()? {
                    Step::End | Step::Truncated => {
                        valid_len = replayer.offset();
                        break;
                    }
                    Step::Record(record) => {
                        let end = replayer.offset();
                        let loc = DocLoc {
                            offset: end - (logio::HEADER_LEN + record.payload.len()) as u64,
                            len: (logio::HEADER_LEN + record.payload.len()) as u32,
                        };
                        apply_record(
                            &record.payload,
                            loc,
                            mode,
                            &mut tables,
                            &mut by_name,
                            &mut next_table_id,
                            &mut declared_indexes,
                            &mut vocab,
                        )?;
                    }
                }
            }
        }

        repair_tail(&path, valid_len)?;

        // The log writer creates the file if this is a fresh database, so the read
        // handle has to be opened after it.
        let log = LogWriter::open_append(&path, sync, valid_len)?;
        let reader = Arc::new(File::open(&path)?);

        for (table_id, index_path) in declared_indexes {
            if let Some(table) = tables.get_mut(&table_id) {
                let mut index = SortedIndex::new(&index_path);
                for (id, doc) in table.all_pairs(Some(reader.as_ref())) {
                    index.insert(id, &doc);
                }
                table.indexes.insert(index_path, index);
            }
        }
        for table in tables.values_mut() {
            table.dead_records = 0;
        }

        Ok(Database {
            path,
            state: RwLock::new(State {
                tables,
                by_name,
                next_table_id,
                log: Some(log),
                reader: Some(reader),
                mode,
            }),
            sync,
            max_docs,
            mode,
            interner: RwLock::new(vocab),
            _lock: lock,
        })
    }

    pub fn mode(&self) -> StorageMode {
        self.mode
    }

    /// Shared field-name vocabulary; the Python layer interns incoming documents
    /// with it before handing them to the engine.
    pub fn interner(&self) -> &RwLock<Interner> {
        &self.interner
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn max_docs(&self) -> Option<usize> {
        self.max_docs
    }

    pub fn sync_mode(&self) -> SyncMode {
        self.sync
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    /* ------------------------------ structure ----------------------------- */

    pub fn table_names(&self) -> Vec<String> {
        let guard = self.read();
        let mut names: Vec<String> = guard.tables.values().map(|t| t.name.clone()).collect();
        names.sort();
        names
    }

    pub fn table_exists(&self, name: &str) -> bool {
        self.read().by_name.contains_key(name)
    }

    /// Idempotent: creating an existing table is a no-op.
    pub fn create_table(&self, name: &str) -> Result<()> {
        if name.is_empty() {
            return Err(Error::BadQuery("table name must not be empty".into()));
        }
        let mut guard = self.write();
        if guard.by_name.contains_key(name) {
            return Ok(());
        }
        let id = guard.next_table_id;
        if guard.tables.contains_key(&id) {
            return Err(Error::Corrupt("table id space exhausted".into()));
        }
        guard.append(&[logio::payload_table_declare(id, name)])?;
        guard.next_table_id = id.checked_add(1).ok_or_else(|| {
            Error::Corrupt("table id space exhausted (maximum reachable)".into())
        })?;
        guard.tables.insert(id, Table::new(name.to_string(), self.mode));
        guard.by_name.insert(name.to_string(), id);
        Ok(())
    }

    pub fn drop_table(&self, name: &str) -> Result<()> {
        let mut guard = self.write();
        let Some(id) = guard.by_name.remove(name) else {
            return Ok(());
        };
        guard.append(&[logio::payload_table_drop(id)])?;
        guard.tables.remove(&id);
        Ok(())
    }

    /* ------------------------------- writing ------------------------------ */

    pub fn insert(&self, table: &str, doc: Value) -> Result<u64> {
        if !doc.is_object() {
            return Err(Error::BadDoc(
                "documents must be JSON objects at the top level".into(),
            ));
        }
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        let ids = insert_locked(&mut guard, id, vec![doc], self.max_docs)?;
        drop(guard);
        self.maybe_compact()?;
        Ok(ids[0])
    }

    pub fn insert_many(&self, table: &str, docs: Vec<Value>) -> Result<Vec<u64>> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        let ids = insert_locked(&mut guard, id, docs, self.max_docs)?;
        drop(guard);
        self.maybe_compact()?;
        Ok(ids)
    }

    /// Convenience for callers holding `serde_json` values (tests, other Rust
    /// code): interns field names with this database's vocabulary first.
    pub fn insert_json(&self, table: &str, doc: &Json) -> Result<u64> {
        let converted = self.convert(doc)?;
        self.insert(table, converted)
    }

    pub fn insert_many_json(&self, table: &str, docs: &[Json]) -> Result<Vec<u64>> {
        let mut converted = Vec::with_capacity(docs.len());
        for doc in docs {
            converted.push(self.convert(doc)?);
        }
        self.insert_many(table, converted)
    }

    fn convert(&self, json: &Json) -> Result<Value> {
        let mut vocab = self.interner.write().unwrap_or_else(|e| e.into_inner());
        Ok(Value::from_json(json, &mut vocab))
    }

    /// `serde_json`-facing wrapper around [`Database::update`].
    pub fn update_json(&self, table: &str, patch: &Json, target: &UpdateTarget) -> Result<usize> {
        let patch = self.convert(patch)?;
        let Value::Obj(patch) = patch else {
            return Err(Error::BadDoc("update payload must be a JSON object".into()));
        };
        self.update(table, &patch, target)
    }

    /// `serde_json`-facing wrapper around [`Database::upsert`].
    pub fn upsert_json(&self, table: &str, doc: &Json, cond: &Json) -> Result<(u64, bool)> {
        let doc = self.convert(doc)?;
        self.upsert(table, &doc, cond)
    }

    /// Shallow merge of `patch` into every targeted document.
    pub fn update(&self, table: &str, patch: &Obj, target: &UpdateTarget) -> Result<usize> {
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        let doc_ids = {
            let reader = guard.reader();
            select_ids(&guard.tables[&id], target, reader)?
        };
        let changed = update_locked(&mut guard, id, patch, &doc_ids)?;
        drop(guard);
        self.maybe_compact()?;
        Ok(changed)
    }

    /// Insert when nothing matches `cond`, otherwise shallow-merge into the first match.
    /// Returns `(doc_id, inserted)`.
    pub fn upsert(&self, table: &str, doc: &Value, cond: &Json) -> Result<(u64, bool)> {
        let Value::Obj(patch) = doc else {
            return Err(Error::BadDoc(
                "documents must be JSON objects at the top level".into(),
            ));
        };
        let node = query::parse(cond)?;
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        let existing = {
            let reader = guard.reader();
            let table = &guard.tables[&id];
            scan_ids(table, &node, reader).into_iter().next()
        };
        let outcome = match existing {
            Some(doc_id) => {
                update_locked(&mut guard, id, patch, &[doc_id])?;
                (doc_id, false)
            }
            None => {
                let ids = insert_locked(&mut guard, id, vec![doc.clone()], self.max_docs)?;
                (ids[0], true)
            }
        };
        drop(guard);
        self.maybe_compact()?;
        Ok(outcome)
    }

    /// Deletes matching documents and returns their ids (TinyDB 5 shape).
    pub fn remove(&self, table: &str, target: &UpdateTarget) -> Result<Vec<u64>> {
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        let doc_ids = {
            let reader = guard.reader();
            select_ids(&guard.tables[&id], target, reader)?
        };
        if doc_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut payloads = Vec::with_capacity(doc_ids.len());
        let mut removed = Vec::with_capacity(doc_ids.len());
        {
            let reader = guard.reader();
            let table = &guard.tables[&id];
            for doc_id in doc_ids {
                if let Some(doc) = table.get(doc_id, reader) {
                    payloads.push(logio::payload_doc_del(id, doc_id));
                    removed.push((doc_id, doc));
                }
            }
        }
        if removed.is_empty() {
            return Ok(Vec::new());
        }
        guard.append(&payloads)?;
        let table = guard.tables.get_mut(&id).expect("table resolved above");
        for (doc_id, doc) in &removed {
            table.remove(*doc_id);
            for index in table.indexes.values_mut() {
                index.remove(*doc_id, doc);
            }
            table.dead_records += 1;
        }
        let ids = removed.into_iter().map(|(doc_id, _)| doc_id).collect();
        drop(guard);
        self.maybe_compact()?;
        Ok(ids)
    }

    /// Drop every document and reset the id sequence. Index definitions survive.
    pub fn truncate(&self, table: &str) -> Result<()> {
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        let (name, index_paths) = {
            let t = &guard.tables[&id];
            (t.name.clone(), t.indexes.keys().cloned().collect::<Vec<_>>())
        };
        let mut payloads = vec![
            logio::payload_table_drop(id),
            logio::payload_table_declare(id, &name),
        ];
        for path in &index_paths {
            payloads.push(logio::payload_index_declare(id, path));
        }
        guard.append(&payloads)?;
        let t = guard.tables.get_mut(&id).expect("table resolved above");
        t.clear();
        t.next_id = 1;
        t.dead_records = 0;
        for index in t.indexes.values_mut() {
            index.clear();
        }
        drop(guard);
        self.compact()
    }

    /* -------------------------------- reading ----------------------------- */

    pub fn get(&self, table: &str, doc_id: u64) -> Result<Option<Arc<Value>>> {
        let guard = self.read();
        let id = guard.table_id(table)?;
        let reader = guard.reader();
        Ok(guard.tables[&id].get(doc_id, reader))
    }

    pub fn all(&self, table: &str) -> Result<Vec<(u64, Arc<Value>)>> {
        let guard = self.read();
        let id = guard.table_id(table)?;
        let reader = guard.reader();
        Ok(guard.tables[&id].all_pairs(reader))
    }

    pub fn count(&self, table: &str) -> Result<usize> {
        let guard = self.read();
        let id = guard.table_id(table)?;
        Ok(guard.tables[&id].len())
    }

    pub fn search(&self, table: &str, query: &Json) -> Result<Vec<(u64, Arc<Value>)>> {
        let node = query::parse(query)?;
        let guard = self.read();
        let id = guard.table_id(table)?;
        let reader = guard.reader();
        Ok(scan(&guard.tables[&id], &node, reader))
    }

    pub fn search_ids(&self, table: &str, query: &Json) -> Result<Vec<u64>> {
        let node = query::parse(query)?;
        let guard = self.read();
        let id = guard.table_id(table)?;
        let reader = guard.reader();
        Ok(scan_ids(&guard.tables[&id], &node, reader))
    }

    /// All ids in ascending order, without materialising documents.
    pub fn all_ids(&self, table: &str) -> Result<Vec<u64>> {
        let guard = self.read();
        let id = guard.table_id(table)?;
        Ok(guard.tables[&id].ids())
    }

    /// Fetch a batch of documents; ids that vanished since the scan are skipped.
    pub fn get_many(&self, table: &str, ids: &[u64]) -> Result<Vec<(u64, Arc<Value>)>> {
        let guard = self.read();
        let id = guard.table_id(table)?;
        let reader = guard.reader();
        let table = &guard.tables[&id];
        Ok(ids
            .iter()
            .filter_map(|doc_id| table.get(*doc_id, reader).map(|doc| (*doc_id, doc)))
            .collect())
    }

    /// Search result rendered as a JSON array, bypassing Python dict construction.
    pub fn search_json(&self, table: &str, query: &Json) -> Result<String> {
        let rows = self.search(table, query)?;
        let mut out = String::with_capacity(rows.len() * 160 + 2);
        out.push('[');
        for (position, (_, doc)) in rows.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            out.push_str(&serde_json::to_string(doc.as_ref())?);
        }
        out.push(']');
        Ok(out)
    }

    /* -------------------------------- indexes ----------------------------- */

    pub fn create_index(&self, table: &str, path: &str) -> Result<()> {
        if path.is_empty() {
            return Err(Error::BadQuery("index path must not be empty".into()));
        }
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        if guard.tables[&id].indexes.contains_key(path) {
            return Ok(());
        }
        let mut index = SortedIndex::new(path);
        {
            let reader = guard.reader();
            for (doc_id, doc) in guard.tables[&id].all_pairs(reader) {
                index.insert(doc_id, doc.as_ref());
            }
        }
        guard.append(&[logio::payload_index_declare(id, path)])?;
        guard
            .tables
            .get_mut(&id)
            .expect("table resolved above")
            .indexes
            .insert(path.to_string(), index);
        Ok(())
    }

    pub fn drop_index(&self, table: &str, path: &str) -> Result<()> {
        let mut guard = self.write();
        let id = guard.table_id(table)?;
        if !guard.tables[&id].indexes.contains_key(path) {
            return Ok(());
        }
        guard.append(&[logio::payload_index_drop(id, path)])?;
        guard
            .tables
            .get_mut(&id)
            .expect("table resolved above")
            .indexes
            .remove(path);
        Ok(())
    }

    pub fn index_names(&self, table: &str) -> Result<Vec<String>> {
        let guard = self.read();
        let id = guard.table_id(table)?;
        let mut names: Vec<String> = guard.tables[&id].indexes.keys().cloned().collect();
        names.sort();
        Ok(names)
    }

    /* ------------------------------ maintenance ---------------------------- */

    pub fn flush(&self) -> Result<()> {
        let mut guard = self.write();
        if let Some(log) = guard.log.as_mut() {
            log.flush()?;
        }
        Ok(())
    }

    /// Rewrite the log with only live records. Readers are blocked for the duration.
    pub fn compact(&self) -> Result<()> {
        let mut guard = self.write();
        if let Some(mut log) = guard.log.take() {
            log.flush()?;
        }
        let outcome = self.rewrite_log(&mut guard);
        if let Err(e) = outcome {
            let len = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            if let Ok(log) = LogWriter::open_append(&self.path, self.sync, len) {
                guard.log = Some(log);
            }
            return Err(e);
        }
        Ok(())
    }

    fn rewrite_log(&self, guard: &mut State) -> Result<()> {
        let tmp = sibling(&self.path, ".compact");
        let result = write_snapshot(&tmp, guard);
        let new_locs = match result {
            Ok(locs) => locs,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                guard.reader = File::open(&self.path).ok().map(Arc::new);
                return Err(e);
            }
        };
        // Windows refuses to replace a file that is still open for reading.
        guard.reader = None;
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            guard.reader = File::open(&self.path).ok().map(Arc::new);
            return Err(e.into());
        }
        let len = fs::metadata(&self.path)?.len();
        let log = LogWriter::open_append(&self.path, self.sync, len)?;
        guard.log = Some(log);
        guard.reader = File::open(&self.path).ok().map(Arc::new);

        for (table_id, locs) in new_locs {
            if let Some(Store::Disk {
                locs: table_locs, ..
            }) = guard.tables.get_mut(&table_id).map(|t| &mut t.store)
            {
                *table_locs = locs;
            }
        }
        for table in guard.tables.values_mut() {
            table.dead_records = 0;
            // Offsets changed under the cached window; drop it rather than serve
            // bytes from the pre-rewrite file.
            if let Store::Disk { cache, .. } = &mut table.store {
                cache
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            }
        }
        Ok(())
    }

    pub fn stats(&self) -> Stats {
        let guard = self.read();
        Stats {
            tables: guard.tables.len(),
            documents: guard.tables.values().map(|t| t.len()).sum(),
            log_bytes: guard.log.as_ref().map(|l| l.len()).unwrap_or(0),
            sync: self.sync,
        }
    }

    pub fn table_info(&self, name: &str) -> Result<TableInfo> {
        let guard = self.read();
        let table = &guard.tables[&guard.table_id(name)?];
        let mut indexes: Vec<String> = table.indexes.keys().cloned().collect();
        indexes.sort();
        Ok(TableInfo {
            name: table.name.clone(),
            documents: table.len(),
            next_id: table.next_id,
            indexes,
        })
    }

    fn maybe_compact(&self) -> Result<()> {
        let needed = {
            let guard = self.read();
            guard.tables.values().any(|t| {
                t.dead_records > COMPACT_MIN_DEAD && t.dead_records > t.len() as u64
            })
        };
        if needed {
            self.compact()?;
        }
        Ok(())
    }
}

/* --------------------------- locked write helpers ------------------------ */

fn insert_locked(
    guard: &mut State,
    id: u16,
    docs: Vec<Value>,
    max_docs: Option<usize>,
) -> Result<Vec<u64>> {
    if let Some(limit) = max_docs {
        let total: usize = guard.tables.values().map(|t| t.len()).sum();
        if total + docs.len() > limit {
            return Err(Error::Capacity(format!(
                "inserting {} documents would reach {} against a limit of {}",
                docs.len(),
                total + docs.len(),
                limit
            )));
        }
    }
    let mode = guard.tables[&id].mode();
    let base = guard.tables[&id].next_id;
    let mut cursor = guard.log_len()?;
    let mut payloads = Vec::with_capacity(docs.len());
    let mut staged = Vec::with_capacity(docs.len());
    let mut ids = Vec::with_capacity(docs.len());
    for (offset, doc) in docs.into_iter().enumerate() {
        let doc_id = base + offset as u64;
        let json = serde_json::to_vec(&doc)?;
        let payload = logio::payload_doc_put(id, doc_id, &json);
        let frame_len = (logio::HEADER_LEN + payload.len()) as u64;
        let loc = DocLoc {
            offset: cursor,
            len: frame_len as u32,
        };
        cursor += frame_len;
        payloads.push(payload);
        ids.push(doc_id);
        staged.push((doc_id, Arc::new(doc), loc));
    }
    guard.append(&payloads)?;
    let table = guard.tables.get_mut(&id).expect("table resolved by caller");
    for (doc_id, doc, loc) in staged {
        for index in table.indexes.values_mut() {
            index.insert(doc_id, &doc);
        }
        let loc = (mode == StorageMode::Disk).then_some(loc);
        table.put(doc_id, doc, loc);
    }
    Ok(ids)
}

fn update_locked(guard: &mut State, id: u16, patch: &Obj, doc_ids: &[u64]) -> Result<usize> {
    let mode = guard.tables[&id].mode();
    let reader = guard.reader.clone();
    let mut cursor = guard.log_len()?;
    let mut payloads = Vec::with_capacity(doc_ids.len());
    let mut staged = Vec::with_capacity(doc_ids.len());
    {
        let table = &guard.tables[&id];
        for doc_id in doc_ids {
            let Some(old) = table.get(*doc_id, reader.as_deref()) else {
                continue;
            };
            let merged = match old.as_ref() {
                Value::Obj(existing) => Value::Obj(existing.merged(patch)),
                // Stored documents are always objects; keep a defensive fallback
                // so a hand-edited log cannot panic the writer.
                other => other.clone(),
            };
            let json = serde_json::to_vec(&merged)?;
            let payload = logio::payload_doc_put(id, *doc_id, &json);
            let frame_len = (logio::HEADER_LEN + payload.len()) as u64;
            let loc = DocLoc {
                offset: cursor,
                len: frame_len as u32,
            };
            cursor += frame_len;
            payloads.push(payload);
            staged.push((*doc_id, Arc::new(merged), loc));
        }
    }
    if staged.is_empty() {
        return Ok(0);
    }
    guard.append(&payloads)?;
    let changed = staged.len();
    let table = guard.tables.get_mut(&id).expect("table resolved by caller");
    for (doc_id, new_doc, loc) in staged {
        let previous = table.get(doc_id, reader.as_deref());
        let loc = (mode == StorageMode::Disk).then_some(loc);
        table.put(doc_id, new_doc.clone(), loc);
        if let Some(old) = previous {
            for index in table.indexes.values_mut() {
                index.remove(doc_id, old.as_ref());
                index.insert(doc_id, &new_doc);
            }
        }
        table.dead_records += 1;
    }
    Ok(changed)
}

/* ------------------------------ scan helpers ----------------------------- */

fn scan(table: &Table, node: &Node, reader: Option<&File>) -> Vec<(u64, Arc<Value>)> {
    match query::plan(node, &table.indexes) {
        Some(candidates) => candidates
            .into_iter()
            .filter_map(|id| {
                let doc = table.get(id, reader)?;
                query::matches(node, doc.as_ref()).then_some((id, doc))
            })
            .collect(),
        None => table
            .ids()
            .into_iter()
            .filter_map(|id| {
                let doc = table.get(id, reader)?;
                query::matches(node, doc.as_ref()).then_some((id, doc))
            })
            .collect(),
    }
}

fn scan_ids(table: &Table, node: &Node, reader: Option<&File>) -> Vec<u64> {
    match query::plan(node, &table.indexes) {
        Some(candidates) => candidates
            .into_iter()
            .filter(|id| {
                table
                    .get(*id, reader)
                    .map(|doc| query::matches(node, doc.as_ref()))
                    .unwrap_or(false)
            })
            .collect(),
        None => table
            .ids()
            .into_iter()
            .filter(|id| {
                table
                    .get(*id, reader)
                    .map(|doc| query::matches(node, doc.as_ref()))
                    .unwrap_or(false)
            })
            .collect(),
    }
}

fn select_ids(table: &Table, target: &UpdateTarget, reader: Option<&File>) -> Result<Vec<u64>> {
    Ok(match target {
        UpdateTarget::All => table.ids(),
        UpdateTarget::Ids(ids) => ids
            .iter()
            .copied()
            .filter(|id| table.contains(*id))
            .collect(),
        UpdateTarget::Query(q) => scan_ids(table, &query::parse(q)?, reader),
    })
}

/* ------------------------------- log replay ------------------------------ */

fn apply_record(
    payload: &[u8],
    loc: DocLoc,
    mode: StorageMode,
    tables: &mut BTreeMap<u16, Table>,
    by_name: &mut HashMap<String, u16>,
    next_table_id: &mut u16,
    declared_indexes: &mut Vec<(u16, String)>,
    vocab: &mut Interner,
) -> Result<()> {
    match logio::decode_payload(payload) {
        Some(Payload::TableDeclare { id, name }) => {
            let name = name.to_string();
            match tables.get_mut(&id) {
                Some(table) => table.name = name.clone(),
                None => {
                    tables.insert(id, Table::new(name.clone(), mode));
                }
            }
            by_name.insert(name, id);
            if id >= *next_table_id {
                *next_table_id = id.saturating_add(1);
            }
        }
        Some(Payload::TableDrop { id }) => {
            if let Some(table) = tables.remove(&id) {
                if by_name.get(&table.name) == Some(&id) {
                    by_name.remove(&table.name);
                }
            }
        }
        Some(Payload::DocPut { table, id, json }) => {
            let entry = tables
                .entry(table)
                .or_insert_with(|| Table::new(format!("__table_{table}"), mode));
            match mode {
                // Disk mode skips decoding entirely: replay becomes a sequential
                // read plus CRC check, which is what makes cold starts cheap.
                StorageMode::Disk => entry.put_loc(id, loc),
                StorageMode::Memory => {
                    let parsed: Json = serde_json::from_slice(json)?;
                    let value = Value::from_json(&parsed, vocab);
                    entry.put(id, Arc::new(value), None);
                }
            }
        }
        Some(Payload::DocDel { table, id }) => {
            if let Some(entry) = tables.get_mut(&table) {
                entry.remove(id);
            }
        }
        Some(Payload::IndexDeclare { table, path }) => {
            declared_indexes.push((table, path.to_string()));
        }
        Some(Payload::IndexDrop { table, path }) => {
            declared_indexes.retain(|(t, p)| !(*t == table && p == path));
        }
        None => {
            return Err(Error::Corrupt(
                "unknown record type; the file was written by a newer format version".into(),
            ))
        }
    }
    Ok(())
}

/// Rewrite the log with only live records. Returns the new locations so disk
/// mode can repoint its index after the file is replaced.
fn write_snapshot(
    tmp: &Path,
    guard: &mut State,
) -> Result<BTreeMap<u16, BTreeMap<u64, DocLoc>>> {
    let file = File::create(tmp)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    let mut cursor: u64 = 0;
    let mut new_locs: BTreeMap<u16, BTreeMap<u64, DocLoc>> = BTreeMap::new();
    let reader = guard.reader.take();
    for (table_id, table) in &mut guard.tables {
        let declare = logio::payload_table_declare(*table_id, &table.name);
        cursor += write_frame(&mut out, &declare)?;
        for path in table.indexes.keys() {
            let declare = logio::payload_index_declare(*table_id, path);
            cursor += write_frame(&mut out, &declare)?;
        }
        if table.mode() == StorageMode::Disk {
            let mut locs = BTreeMap::new();
            for id in table.ids() {
                let Some(doc) = table.get(id, reader.as_deref()) else {
                    continue;
                };
                let json = serde_json::to_vec(doc.as_ref())?;
                let payload = logio::payload_doc_put(*table_id, id, &json);
                let frame_len = (logio::HEADER_LEN + payload.len()) as u64;
                write_frame(&mut out, &payload)?;
                locs.insert(
                    id,
                    DocLoc {
                        offset: cursor,
                        len: frame_len as u32,
                    },
                );
                cursor += frame_len;
            }
            new_locs.insert(*table_id, locs);
        } else {
            for id in table.ids() {
                let Some(doc) = table.get(id, reader.as_deref()) else {
                    continue;
                };
                let json = serde_json::to_vec(doc.as_ref())?;
                let payload = logio::payload_doc_put(*table_id, id, &json);
                cursor += write_frame(&mut out, &payload)?;
            }
        }
    }
    guard.reader = reader;
    out.flush()?;
    out.get_ref().sync_all()?;
    Ok(new_locs)
}

fn write_frame(out: &mut BufWriter<File>, payload: &[u8]) -> Result<u64> {
    let mut frame = Vec::with_capacity(logio::HEADER_LEN + payload.len());
    logio::encode_record(payload, &mut frame);
    out.write_all(&frame)?;
    Ok(frame.len() as u64)
}

fn repair_tail(path: &Path, valid_len: u64) -> Result<()> {
    match fs::metadata(path) {
        Ok(meta) if meta.len() > valid_len => {
            let file = OpenOptions::new().write(true).open(path)?;
            file.set_len(valid_len)?;
            file.sync_all()?;
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Read up to `buf.len()` bytes at `offset`; a short read means end of file.
#[cfg(windows)]
fn read_up_to_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    let mut filled = 0;
    while filled < buf.len() {
        let read = file.seek_read(&mut buf[filled..], offset + filled as u64)?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

#[cfg(not(windows))]
fn read_up_to_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    let mut filled = 0;
    while filled < buf.len() {
        let read = file.read_at(&mut buf[filled..], offset + filled as u64)?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}
