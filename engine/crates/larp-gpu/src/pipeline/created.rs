//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Three files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside ([`note`]); the files are read and written by whoever saves
//! ([`save`]: the blobs' writer, and the end). A run's first save scans the
//! files for keys and hashes on the saving thread. A file's
//! reading ends at the first record that does not read (one a kill cut
//! short), and the next append writes over it.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::PCSTR;

use super::Shader;
use super::host::GraphicsState;

const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
const QUADS_FILE: &str = "quad-pipelines.txt";

/// The stages a record names, by their number in it.
const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        Record { shaders: Vec::new(), count: 0, state: stream.then(Vec::new) }
    }

    pub(crate) fn shader(&mut self, s: &Shader) {
        let (Some(stage), Ok(hash)) = (STAGES.iter().position(|&n| n == s.stage), u64::from_str_radix(&s.hash, 16))
        else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&hash.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, kind: u32, at: *const u8, size: usize) {
        let Some(state) = &mut self.state else { return };
        let mut data = Vec::new();
        if kind == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    return;
                }
                let elements = std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                data.extend_from_slice(&layout.NumElements.to_le_bytes());
                for e in elements {
                    let name = CStr::from_ptr(e.SemanticName.0.cast()).to_bytes();
                    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    data.extend_from_slice(name);
                    for field in [
                        e.SemanticIndex,
                        e.Format.0 as u32,
                        e.InputSlot,
                        e.AlignedByteOffset,
                        e.InputSlotClass.0 as u32,
                        e.InstanceDataStepRate,
                    ] {
                        data.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(at.add(4), size.saturating_sub(4)) });
        }
        state.extend_from_slice(&kind.to_le_bytes());
        state.extend_from_slice(&(data.len() as u32).to_le_bytes());
        state.extend_from_slice(&data);
    }

    fn body(&self) -> Vec<u8> {
        let mut body = vec![self.count];
        body.extend_from_slice(&self.shaders);
        body.push(u8::from(self.state.is_some()));
        body.extend_from_slice(self.state.as_deref().unwrap_or_default());
        body
    }
}

/// This run's creations: their keys and their shaders' hashes, and what
/// of them is not looked up in the files yet (records by key, containers
/// by hash); and the pipelines a draw asked a quad mask variant of.
#[derive(Default)]
struct Noted {
    keys: HashSet<String>,
    fresh: Vec<(String, Vec<u8>)>,
    shaders: HashSet<String>,
    fresh_shaders: Vec<(String, Arc<[u8]>)>,
    quads: HashSet<String>,
    fresh_quads: Vec<String>,
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.keys.insert(key.to_owned()) {
        noted.fresh.push((key.to_owned(), record.body()));
        for s in shaders {
            if noted.shaders.insert(s.hash.clone()) {
                noted.fresh_shaders.push((s.hash.clone(), s.container.clone()));
            }
        }
    }
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(key.to_owned()) {
        noted.fresh_quads.push(key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|n| !n.fresh.is_empty() || !n.fresh_shaders.is_empty() || !n.fresh_quads.is_empty())
}

/// The files as the saves of this run know them: the keys of the list's
/// records, the hashes of the stored containers, each file's length up to
/// its last whole record, and the pipelines with a quad mask variant.
struct Disk {
    keys: HashSet<String>,
    whole: u64,
    shaders: HashSet<String>,
    shaders_whole: u64,
    quads: HashSet<String>,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

/// Read a fixed snapshot of the append-only prefix. A missing file starts
/// at zero. An I/O failure must never become permission to truncate a file.
fn scan_file(path: &Path, tag: &[u8; 8], visit: impl FnMut(&[u8]) -> bool) -> io::Result<u64> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let size = file.metadata()?.len();
    scan(BufReader::with_capacity(256 * 1024, file.take(size)), size, tag, visit)
}

/// Borrow complete bodies from the current window. Reuse one scratch
/// allocation for straddling records, checking the length before growing it.
/// The offset advances only after the consumer accepts the complete body.
fn scan(
    mut input: impl BufRead,
    size: u64,
    tag: &[u8; 8],
    mut visit: impl FnMut(&[u8]) -> bool,
) -> io::Result<u64> {
    let mut whole = tag.len() as u64;
    if size < whole {
        return Ok(0);
    }
    let mut header = [0; 8];
    input.read_exact(&mut header)?;
    if &header != tag {
        return Ok(0);
    }
    let mut scratch = Vec::new();
    while size - whole >= 4 {
        let mut prefix = [0; 4];
        input.read_exact(&mut prefix)?;
        let len = u32::from_le_bytes(prefix) as usize;
        if len as u64 > size - whole - 4 {
            break;
        }
        let window = input.fill_buf()?;
        if window.len() >= len {
            if !visit(&window[..len]) {
                break;
            }
            input.consume(len);
        } else {
            if scratch.len() < len {
                scratch.try_reserve_exact(len - scratch.len()).map_err(io::Error::other)?;
                scratch.resize(len, 0);
            }
            input.read_exact(&mut scratch[..len])?;
            if !visit(&scratch[..len]) {
                break;
            }
        }
        whole += 4 + len as u64;
    }
    Ok(whole)
}

fn scan_list(dir: &Path, mut visit: impl FnMut(Listed)) -> io::Result<u64> {
    let mut states = HashMap::new();
    scan_file(&dir.join(FILE), TAG, |body| {
        let Some(record) = listed(body, &mut states) else { return false };
        visit(record);
        true
    })
}

fn scan_shaders(dir: &Path, mut visit: impl FnMut(blake3::Hash, &[u8])) -> io::Result<u64> {
    scan_file(&dir.join(SHADERS_FILE), SHADERS_TAG, |container| {
        visit(blake3::hash(container), container);
        true
    })
}

impl Disk {
    fn load(dir: &Path) -> io::Result<Self> {
        let mut keys = HashSet::new();
        let whole = scan_list(dir, |record| {
            keys.insert(record.key());
        })?;
        let mut shaders = HashSet::new();
        let shaders_whole = scan_shaders(dir, |hash, _| {
            shaders.insert(hash.to_hex()[..16].to_owned());
        })?;
        Ok(Self { keys, whole, shaders, shaders_whole, quads: quads() })
    }
}

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append(path: &Path, whole: u64, tag: &[u8; 8], bodies: &[(String, impl AsRef<[u8]>)]) -> std::io::Result<u64> {
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(whole)?;
    file.seek(SeekFrom::End(0))?;
    let mut out = BufWriter::with_capacity(256 * 1024, file);
    if whole == 0 {
        out.write_all(tag)?;
    }
    for (_, body) in bodies {
        let body = body.as_ref();
        let len = u32::try_from(body.len()).map_err(io::Error::other)?;
        out.write_all(&len.to_le_bytes())?;
        out.write_all(body)?;
    }
    out.flush()?;
    out.get_ref().sync_data()?;
    out.stream_position()
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
pub(crate) fn save() -> Option<std::io::Result<(usize, usize)>> {
    let dir = super::blobs::dir()?;
    // Held over the writes: one save at a time.
    let mut disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    // Leave pending records in NOTED until both files have been indexed.
    // A failed scan can be retried without losing creations or writing a
    // partial index back over a valid cache.
    if disk.is_none() {
        if !waiting() {
            return None;
        }
        match Disk::load(dir) {
            Ok(index) => *disk = Some(index),
            Err(e) => return Some(Err(e)),
        }
    }
    let disk = disk.as_mut()?;
    let (fresh, fresh_shaders, fresh_quads) = {
        let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let noted = noted.as_mut()?;
        (
            std::mem::take(&mut noted.fresh),
            std::mem::take(&mut noted.fresh_shaders),
            std::mem::take(&mut noted.fresh_quads),
        )
    };
    if fresh.is_empty() && fresh_shaders.is_empty() && fresh_quads.is_empty() {
        return None;
    }
    let new_shaders: Vec<_> = fresh_shaders.into_iter().filter(|(hash, _)| !disk.shaders.contains(hash)).collect();
    let new: Vec<_> = fresh.into_iter().filter(|(key, _)| !disk.keys.contains(key)).collect();
    let new_quads: Vec<_> = fresh_quads.into_iter().filter(|key| !disk.quads.contains(key)).collect();
    let put_back = |new_shaders, new, new_quads: Vec<String>| {
        if let Some(noted) = NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            noted.fresh_shaders.extend::<Vec<_>>(new_shaders);
            noted.fresh.extend::<Vec<_>>(new);
            noted.fresh_quads.extend(new_quads);
        }
    };
    if !new_shaders.is_empty() {
        match append(&dir.join(SHADERS_FILE), disk.shaders_whole, SHADERS_TAG, &new_shaders) {
            Ok(whole) => {
                disk.shaders_whole = whole;
                disk.shaders.extend(new_shaders.into_iter().map(|(hash, _)| hash));
            }
            Err(e) => {
                put_back(new_shaders, new, new_quads);
                return Some(Err(e));
            }
        }
    }
    if !new.is_empty() {
        match append(&dir.join(FILE), disk.whole, TAG, &new) {
            Ok(whole) => disk.whole = whole,
            Err(e) => {
                put_back(Vec::new(), new, new_quads);
                return Some(Err(e));
            }
        }
    }
    let count = new.len();
    disk.keys.extend(new.into_iter().map(|(key, _)| key));
    if !new_quads.is_empty() {
        let written = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(QUADS_FILE)).and_then(|mut file| {
            file.write_all(new_quads.iter().map(|key| format!("{key}\n")).collect::<String>().as_bytes())
        });
        match written {
            Ok(()) => disk.quads.extend(new_quads),
            Err(e) => {
                put_back(Vec::new(), Vec::new(), new_quads);
                return Some(Err(e));
            }
        }
    }
    Some(Ok((count, disk.keys.len())))
}

/// The container of every shader a listed creation names, by its hash as
/// logged; empty with no cache folder or no file.
pub(crate) fn containers(list: &[Listed]) -> HashMap<String, Arc<Shader>> {
    let Some(dir) = super::blobs::dir() else { return HashMap::new() };
    let mut stages = HashMap::new();
    for (stage, hash) in list.iter().flat_map(|p| &p.shaders) {
        stages.entry(hash.as_str()).or_insert(*stage);
    }
    let mut stored = HashMap::new();
    if let Err(error) = scan_shaders(dir, |hash, container| {
        // Intern from the read window, before it advances. The queue and writer
        // can share these immutable bytes instead of copying the entire archive.
        let short = hash.to_hex();
        if let Some(&stage) = stages.get(&short[..16]) {
            let shader = super::shader_hashed(stage, container, hash);
            stored.insert(shader.hash.clone(), shader);
        }
    }) {
        tracing::warn!(%error, "pipeline creations: shader cache read failed");
        return HashMap::new();
    }
    stored
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    let Some(dir) = super::blobs::dir() else { return HashSet::new() };
    let listed = std::fs::read_to_string(dir.join(QUADS_FILE)).unwrap_or_default();
    listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// One creation read back from the file.
pub(crate) struct Listed {
    /// Stage and container hash, as `Shader` has them.
    pub(crate) shaders: Vec<(&'static str, String)>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
}

impl Listed {
    /// The graphics state the title's call made of these subobjects.
    fn graphics(mut at: Reader<'_>) -> Option<GraphicsState> {
        let mut graphics = GraphicsState::default();
        while !at.0.is_empty() {
            let kind = at.u32()?;
            let len = at.u32()? as usize;
            let data = at.bytes(len)?;
            if kind == INPUT_LAYOUT {
                let Some((names, elements)) = input_layout(data) else { continue };
                let layout =
                    D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: elements.as_ptr(), NumElements: elements.len() as u32 };
                let mut subobject = [0u64; 3];
                subobject[0] = u64::from(kind);
                // SAFETY: the layout fits at +8 of the 24 bytes; the state
                // copies the elements and their names (`names` and
                // `elements` live until after the call).
                unsafe {
                    subobject.as_mut_ptr().cast::<u8>().add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().write_unaligned(layout);
                    graphics.read(kind, subobject.as_ptr().cast());
                }
                drop(names);
            } else {
                // The type, then the data as the title had it at +4; the
                // room of the largest subobject, so a short record reads
                // zeros.
                let mut subobject = [0u8; 4 + 336];
                subobject[..4].copy_from_slice(&kind.to_le_bytes());
                let len = data.len().min(336);
                subobject[4..4 + len].copy_from_slice(&data[..len]);
                // SAFETY: a whole subobject of any type the state reads.
                unsafe { graphics.read(kind, subobject.as_ptr()) };
            }
        }
        Some(graphics)
    }

    /// The key the title pipeline has across runs (`make::key_of`).
    pub(crate) fn key(&self) -> String {
        super::make::key_of(self.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())), self.graphics.as_deref())
    }
}

/// An input layout's names and elements from a record's data.
fn input_layout(data: &[u8]) -> Option<(Vec<CString>, Vec<D3D12_INPUT_ELEMENT_DESC>)> {
    let mut at = Reader(data);
    let count = at.u32()?;
    let mut names = Vec::new();
    let mut fields = Vec::new();
    for _ in 0..count {
        let len = at.u32()? as usize;
        names.push(CString::new(at.bytes(len)?).ok()?);
        fields.push([at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?]);
    }
    let elements = names
        .iter()
        .zip(fields)
        .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: f[0],
            Format: DXGI_FORMAT(f[1] as i32),
            InputSlot: f[2],
            AlignedByteOffset: f[3],
            InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
            InstanceDataStepRate: f[5],
        })
        .collect();
    Some((names, elements))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
}

/// One record's body.
fn listed(body: &[u8], states: &mut HashMap<Vec<u8>, Arc<GraphicsState>>) -> Option<Listed> {
    let mut at = Reader(body);
    let mut shaders = Vec::new();
    for _ in 0..at.u8()? {
        let stage = *STAGES.get(usize::from(at.u8()?))?;
        shaders.push((stage, format!("{:016x}", at.u64()?)));
    }
    // Different shader combinations often use byte-identical state streams.
    // Only the decoded state survives the scan. Never intern a partial record.
    let graphics = if at.u8()? == 0 {
        None
    } else if let Some(state) = states.get(at.0) {
        Some(state.clone())
    } else {
        let bytes = at.0;
        let state = Arc::new(Listed::graphics(at)?);
        states.insert(bytes.to_vec(), state.clone());
        Some(state)
    };
    Some(Listed { shaders, graphics })
}

/// Every creation the file holds; empty with no cache
/// folder or no file.
pub(crate) fn list() -> Vec<Listed> {
    let Some(dir) = super::blobs::dir() else { return Vec::new() };
    let mut records = Vec::new();
    if let Err(error) = scan_list(dir, |record| records.push(record)) {
        tracing::warn!(%error, "pipeline creations: pipeline cache read failed");
        return Vec::new();
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(cache: &mut Vec<u8>, body: &[u8]) {
        cache.extend_from_slice(&(body.len() as u32).to_le_bytes());
        cache.extend_from_slice(body);
    }

    #[test]
    fn writer_replaces_incomplete_tail_and_shares_shader_bytes() {
        let dir = std::env::temp_dir().join(format!("k9-shader-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(SHADERS_FILE);
        let body: Arc<[u8]> = vec![37; 300_000].into();
        let first = append(&path, 0, SHADERS_TAG, &[("a".into(), body.clone())]).unwrap();
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(&[0xff; 32]).unwrap();
        let end = append(&path, first, SHADERS_TAG, &[("b".into(), vec![7, 8])]).unwrap();
        let mut expected = SHADERS_TAG.to_vec();
        push(&mut expected, &body);
        push(&mut expected, &[7, 8]);
        assert_eq!(end, expected.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        let a = super::super::shader("pixel", &body);
        let b = super::super::shader_hashed("pixel", &body, blake3::hash(&body));
        assert!(Arc::ptr_eq(&a.container, &b.container));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn every_cut_and_buffer_boundary_preserves_complete_shader_records() {
        let bodies: [&[u8]; 4] = [b"a", b"body larger than a small window", b"", b"last"];
        let mut cache = SHADERS_TAG.to_vec();
        let mut ends = Vec::new();
        for body in bodies {
            push(&mut cache, body);
            ends.push(cache.len());
        }
        for capacity in [1, 3, 7, 13, 32, 128] {
            for cut in 0..=cache.len() {
                let reader = BufReader::with_capacity(capacity, &cache[..cut]);
                let mut seen = 0;
                let whole = scan(reader, cut as u64, SHADERS_TAG, |body| {
                    assert_eq!(body, bodies[seen]);
                    seen += 1;
                    true
                })
                .unwrap();
                let expected = ends.partition_point(|&end| end <= cut);
                let prefix = if cut >= SHADERS_TAG.len() { SHADERS_TAG.len() } else { 0 };
                assert_eq!(seen, expected);
                assert_eq!(whole as usize, ends[..expected].last().copied().unwrap_or(prefix));
            }
        }
    }

    #[test]
    fn identical_streams_share_state_but_masks_and_truncated_streams_do_not() {
        let mut states = HashMap::new();
        let mut body = vec![1, 0];
        body.extend_from_slice(&7u64.to_le_bytes());
        body.push(1);
        body.extend_from_slice(&9u32.to_le_bytes());
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        let a = listed(&body, &mut states).unwrap();
        body[2] = 8;
        let b = listed(&body, &mut states).unwrap();
        assert_ne!(a.key(), b.key());
        assert!(Arc::ptr_eq(a.graphics.as_ref().unwrap(), b.graphics.as_ref().unwrap()));
        body[19] = 2;
        let c = listed(&body, &mut states).unwrap();
        assert_ne!(b.key(), c.key());
        assert!(listed(&body[..body.len() - 1], &mut states).is_none());
        assert_eq!(states.len(), 2);
        assert!(listed(&[0, 0], &mut states).unwrap().graphics.is_none());
    }

    #[test]
    fn rejected_pipeline_stops_before_its_length_prefix() {
        let mut cache = TAG.to_vec();
        let mut body = vec![1, 5];
        body.extend_from_slice(&0x1234_u64.to_le_bytes());
        body.push(0);
        push(&mut cache, &body);
        let valid = cache.len();
        push(&mut cache, &[1, 255]); // stage number outside STAGES
        push(&mut cache, &body);
        let mut accepted = Vec::new();
        let reader = BufReader::with_capacity(3, cache.as_slice());
        let whole = scan(reader, cache.len() as u64, TAG, |bytes| {
            let Some(record) = listed(bytes, &mut HashMap::new()) else { return false };
            accepted.extend(record.shaders);
            true
        })
        .unwrap();
        assert_eq!(whole, valid as u64);
        assert_eq!(accepted, [("compute", "0000000000001234".to_owned())]);
    }

    #[test]
    fn invalid_tag_and_incomplete_lengths_do_not_allocate_or_visit() {
        let mut cache = TAG.to_vec();
        cache.extend_from_slice(&u32::MAX.to_le_bytes());
        let size = cache.len() as u64;
        assert_eq!(scan(cache.as_slice(), size, SHADERS_TAG, |_| unreachable!()).unwrap(), 0);
        assert_eq!(scan(cache.as_slice(), size, TAG, |_| unreachable!()).unwrap(), TAG.len() as u64);
    }

    #[test]
    fn short_read_after_snapshot_is_an_error_not_a_recovery_offset() {
        let mut cache = SHADERS_TAG.to_vec();
        push(&mut cache, b"whole");
        push(&mut cache, b"short");
        let size = cache.len() as u64;
        let reader = BufReader::with_capacity(2, &cache[..cache.len() - 1]);
        let error = scan(reader, size, SHADERS_TAG, |_| true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
}
