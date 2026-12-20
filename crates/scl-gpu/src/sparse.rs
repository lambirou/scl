//! Buffers whose card memory follows their use: ray tracing's structure memory and positions'
//! pool (`crate::rt`) and the buffers of streamed geometry's pieces (`crate::pieces`), named by
//! addresses that must not change but used in a part of their size.
//!
//! A [`Sparse`] is a D3D12 reserved buffer (`CreateReservedResource`): its address range is its
//! whole size, and card memory is mapped into it chunk by chunk, a chunk a whole number of
//! 64 KiB tiles (`ID3D12CommandQueue::UpdateTileMappings`, whose ranges count "in tiles (not
//! bytes)"; a reserved resource may "have tiles from multiple heaps"). The memory of a chunk is
//! a piece of a heap of `crate::heaps` (kind `Card`, [`crate::heaps::Tiles`]), counted in the
//! memory account (`crate::hostmem`, the pool of the buffer's [`Class`]) while the chunk holds
//! it and back in the heaps when it does not. A buffer's layout is row-major, reserved or not, so its bytes
//! are where a whole buffer's are.
//!
//! Reserved resources need tiled resources tier 1 (`D3D12_FEATURE_D3D12_OPTIONS`); below it
//! they "cannot be used, not even for buffers". There, or where the creation fails,
//! [`Sparse::new`] makes nothing and the caller makes the buffer whole.
//!
//! "Mappings start off all NULL when a resource is initially created", and on tier 1 "GPU
//! reads or writes to NULL mappings are undefined": nothing may touch a chunk that is not
//! mapped. So what uses bytes of a buffer holds a [`Span`] of them ([`Sparse::span`]): each
//! chunk it touches counts one more user, and a chunk with no memory takes its piece then, at
//! the call, so that a want of heap memory is known where the work can still be refused. The
//! span's drop counts the users down. A chunk is unmapped (no memory), taken (its piece, the
//! mapping not yet on a queue) or mapped. A taken chunk whose users go to none gives its piece
//! back at once: nothing on a queue maps it. A mapped chunk with no user for [`IDLE_US`] is
//! unmapped: a structure freed and another built in its place a frame later costs no queue
//! operation. Under card-memory pressure ([`crate::cardmem::pressure_level`] > 0), idle
//! chunks of [`Class::Geometry`] are unmapped after [`PRESSURE_IDLE_US`] instead, oldest
//! first and at most [`PRESSURE_BATCH_BYTES`] per [`send`]; the other classes keep
//! [`IDLE_US`].
//!
//! Acceleration structures (the ray-tracing specification, "Acceleration structure memory
//! restrictions"): "if a tile is ever mapped into an ASB and a non-ASB simultaneously ... this
//! is an error", so a piece is in one buffer at a time: it goes back to the heaps only after
//! its mapping to NULL has run ([`send`]), and a buffer that ends maps its chunks to NULL
//! before its pieces go. "Mapping a tile into or out of an acceleration structure invalidates
//! that tile's contents": a chunk is mapped before the first build into it, and unmapped only
//! with no user, so with no structure that lies in it.
//!
//! The queue operations ([`send`], from `Host::submit` beside the layer's other sends, ahead of
//! the submission's lists and under the submission lock): every taken chunk is mapped, on the
//! graphics queue, the send marked so that every compute submission from here on goes behind
//! it; every chunk to be unmapped is mapped to NULL there, behind every compute flight in the
//! air, and its piece goes back once the submission has finished (`crate::host::retire`). All
//! of a buffer's mappings go to the one queue, so they run in the order they were decided. A
//! span taken while a list is recorded has its chunks mapped at the start of the next
//! submission, whichever it is, ahead of that submission's lists; the list is submitted then or
//! later, behind the mapping in the graphics queue's order or by the compute queue's wait for
//! the sends.
//!
//! The pieces' buffers ([`Class::Geometry`]) are written from the copy queue (a piece's bytes
//! going up, `Host::pieces_send`), which nothing above orders against the graphics queue. So
//! every send that maps or unmaps a chunk of theirs is followed by a signal of a fence of its
//! own on the graphics queue (`Host::geometry_tiles_sent`), and the copy queue waits for it
//! before the copies of that submission or any later one (`Host::copies_behind_tiles`): no copy
//! to another chunk of the buffer runs while the graphics queue updates its tile mappings, and
//! a copy into a piece runs with the piece's chunks mapped. An unmap alone signals it too: a
//! copy sent after the update could otherwise write another chunk of the same buffer while the
//! graphics queue maps a chunk to NULL. A copy queued for a piece released since may run with
//! its chunk unmapped, and is dropped there: such a buffer is reserved only from tier 2, where
//! "writes to NULL mappings are discarded" and reads of them give zeros (a read rounded up past
//! a piece's end may reach a chunk with no memory).
//!
//! Lock order: [`SPARSE`] is taken under any of `crate::rt`'s locks (a span dropped with a
//! structure's record, a range of the positions' pool, what a top level holds or what a heap
//! slot shows, under the lock of what held it) and under `crate::pieces`' state (a piece's
//! span taken and dropped), never before one; under it only the heaps'
//! lock is taken (a chunk's piece taken or given back), and under that the list of what was
//! made (`crate::made`, a new heap). The submission lock is held around
//! [`send`] and never taken under [`SPARSE`]; nothing is retired under it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// D3D12's tile.
const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

/// How long a mapped chunk stands with no user before it is unmapped, in microseconds.
///
/// 30 s, not the 2 s it was: an unmap is an `UpdateTileMappings` on the
/// graphics queue that every copy-queue send then waits for
/// (`Host::copies_behind_tiles`), and at 2 s a structure freed and rebuilt, or
/// a piece of streamed geometry released and taken again a few seconds later,
/// paid two mappings and two cross-queue waits for it. Memory held for the
/// extra half minute is memory the card's budget already counted while the
/// chunk was mapped.
const IDLE_US: u64 = 30_000_000;

/// How long a mapped chunk of streamed geometry stands with no user under
/// card-memory pressure, in microseconds ([`send`]).
const PRESSURE_IDLE_US: u64 = 500_000;

/// The most bytes of idle geometry chunks one submission unmaps under pressure, shared by
/// every [`send`] of that submission ([`begin_submission`]).
const PRESSURE_BATCH_BYTES: u64 = 32 << 20;

/// What a buffer is for, for the counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// The positions' pool.
    Positions = 0,
    /// The title's structure memory.
    Structures = 1,
    /// The buffers of streamed geometry's pieces.
    Geometry = 2,
}

/// How many [`Class`]es there are.
const CLASSES: usize = 3;

impl Class {
    /// The pool of the memory account its chunks' memory is counted in.
    fn pool(self) -> crate::hostmem::Pool {
        match self {
            Class::Positions | Class::Structures => crate::hostmem::Pool::RayTracing,
            Class::Geometry => crate::hostmem::Pool::Geometry,
        }
    }

    /// The least tiled resources tier a buffer of it is reserved at: where nothing touches a
    /// chunk that is not mapped, the first; where a read or a late write may (module comment,
    /// the pieces' buffers), the second.
    fn tier(self) -> i32 {
        match self {
            Class::Positions | Class::Structures => D3D12_TILED_RESOURCES_TIER_1.0,
            Class::Geometry => D3D12_TILED_RESOURCES_TIER_2.0,
        }
    }
}

/// A reserved buffer, mapped where it is used. Its memory is let go when the last holder drops
/// it: the owner and every [`Span`] of it.
pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    width: u64,
    /// A chunk's bytes: whole tiles.
    chunk: u64,
    class: Class,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Sparse {}
// SAFETY: as above.
unsafe impl Sync for Sparse {}

/// Chunks `first` to `last` of a [`Sparse`] in use: mapped from the next submission on, and not
/// unmapped while the span is held.
pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

/// A chunk's idle state: its users, whether its mapping was sent, and since when it has had no
/// user (the time its last user went, in [`crate::host::now_us`]'s microseconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChunkState {
    users: u32,
    mapped: bool,
    idle_at: Option<u64>,
}

/// What [`ChunkState::released`] leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Released {
    /// A user is left.
    Held,
    /// No user is left and the chunk is mapped: idle since this time.
    Idle(u64),
    /// No user is left and the chunk was never mapped: its piece goes now.
    Unmapped,
}

impl ChunkState {
    /// A new chunk taken for a span: one user, not mapped yet.
    fn taken() -> Self {
        Self {
            users: 1,
            mapped: false,
            idle_at: None,
        }
    }

    /// A span uses the chunk: one user more and any idle deadline cancelled.
    fn used(&mut self) {
        self.users = self.users.saturating_add(1);
        self.idle_at = None;
    }

    /// One user goes, at `now` microseconds.
    fn released(&mut self, now: u64) -> Released {
        self.users = self.users.saturating_sub(1);
        if self.users > 0 {
            return Released::Held;
        }
        if self.mapped {
            self.idle_at = Some(now);
            Released::Idle(now)
        } else {
            Released::Unmapped
        }
    }
}

/// A chunk with memory: its idle state and its piece.
struct Chunk {
    state: ChunkState,
    tiles: crate::heaps::Tiles,
}

/// A buffer alive, by its id: its chunks with memory, by index. `dead`: its owner and spans are
/// gone; its mapped chunks are mapped to NULL at the next [`send`], then it goes.
struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
}

/// Idle chunks with no user, oldest first: streamed geometry separately (it has a shorter grace
/// under pressure) from the ray-tracing classes.
struct IdleQueues {
    geometry: VecDeque<(u64, u64, u32)>,
    other: VecDeque<(u64, u64, u32)>,
}

impl IdleQueues {
    const fn new() -> Self {
        Self {
            geometry: VecDeque::new(),
            other: VecDeque::new(),
        }
    }
}

/// The buffers alive and the work for the next [`send`]: chunks taken (to be mapped), chunks
/// whose last user went (by that time, oldest first; one used again since is passed over), and
/// buffers ended with chunks mapped.
struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: IdleQueues,
    dead: Vec<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> = Mutex::new(Registry {
    buffers: BTreeMap::new(),
    next: 0,
    to_map: BTreeSet::new(),
    idle: IdleQueues::new(),
    dead: Vec::new(),
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether [`send`] has immediate work (`to_map` or `dead` non-empty):
/// set under [`SPARSE`]'s lock, read without it.
static URGENT: AtomicBool = AtomicBool::new(false);

/// Idle geometry bytes the current submission may still unmap under pressure
/// ([`begin_submission`], [`send`]): shared by every send of that submission.
static SUBMISSION_PRESSURE_BYTES: AtomicU64 = AtomicU64::new(PRESSURE_BATCH_BYTES);

/// Gives the submission being prepared its full pressure reclaim budget (under the submission
/// lock, before its first [`send`]).
pub(crate) fn begin_submission() {
    SUBMISSION_PRESSURE_BYTES.store(PRESSURE_BATCH_BYTES, Ordering::Release);
}

/// Earliest `crate::host::now_us()` timestamp at which the oldest entry in
/// `idle` becomes eligible to unmap (`u64::MAX`: `idle` is empty). Avoids
/// locking [`SPARSE`] on every submission during the idle grace period. The
/// deadline includes the pressure-shortened geometry grace when pressure is
/// active, and [`NEXT_GEOMETRY_US`] makes a later pressure rise wake at the
/// shorter geometry deadline.
static NEXT_IDLE_US: AtomicU64 = AtomicU64::new(u64::MAX);

/// Earliest `crate::host::now_us()` timestamp at which a geometry chunk in
/// `idle` went idle (`u64::MAX`: none). Used with [`PRESSURE_IDLE_US`] to wake
/// [`send`] when pressure starts after a chunk went idle under the normal
/// grace.
static NEXT_GEOMETRY_US: AtomicU64 = AtomicU64::new(u64::MAX);

/// The device's tiled resources tier, asked once (-1: not yet).
static TIER: AtomicI32 = AtomicI32::new(-1);

/// Per [`Class`]: reserved buffers alive, their bytes, bytes of chunks with memory, chunks
/// mapped; buffers made whole in place of reserved ones and spans refused for want of heap
/// memory, since the start; chunks mapped and unmapped since the last report.
static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// The device's tiled resources tier (0 where it is not known).
fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    let mut tier = if asked.is_ok() {
        options.TiledResourcesTier.0
    } else {
        0
    };
    // `SCL_RT_WHOLE`: the buffers are made whole whatever the device has, for a frame
    // capture: a replay builds the structures again in buffers it maps itself, and one of a
    // capture with reserved buffers stopped the card in a structure build (NVIDIA Nsight
    // Graphics 2026.4 under Proton; whether the mappings are why is not shown).
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && crate::envshim::var_os("SCL_RT_WHOLE").is_some() {
        tracing::info!(
            tier,
            "SCL_RT_WHOLE: ray tracing's structure memory and positions' pool are made whole although the host \
             device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(
            tier,
            "no tiled resources on the host device: ray tracing's structure memory and positions' pool and the buffers of \
             streamed geometry are made whole"
        );
    } else {
        tracing::info!(
            tier,
            "tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, \
             mapped where they are used; the buffers of streamed geometry too from tier 2"
        );
    }
    tier
}

/// A buffer of `class` was made whole where a reserved one was asked for (counted).
pub(crate) fn whole(class: Class) {
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

/// Round a non-empty byte width up to whole chunks without overflowing.
fn round_up_to_chunk(size: u64, chunk: u64) -> Option<u64> {
    if chunk == 0 {
        return None;
    }
    let size = size.max(1);
    let remainder = size % chunk;
    if remainder == 0 {
        Some(size)
    } else {
        size.checked_add(chunk - remainder)
    }
}

/// The inclusive chunk range touched by a byte span, clamped to the buffer.
fn span_chunks(width: u64, chunk: u64, at: u64, len: u64) -> Option<(u32, u32)> {
    if chunk == 0 || at >= width {
        return None;
    }
    // A zero-length use still holds the byte at `at`. Saturation makes an
    // oversized range cover the remaining buffer instead of wrapping back
    // to an earlier chunk.
    let end = at.saturating_add(len.max(1)).min(width);
    Some(((at / chunk) as u32, ((end - 1) / chunk) as u32))
}

impl Sparse {
    /// A reserved buffer of `size` bytes (on `chunk`, whole tiles) starting in `state`, with
    /// unordered access, nothing mapped. `None` below the tiled resources tier its class needs
    /// ([`Class::tier`]) or where it cannot be made (said once): the caller makes the buffer
    /// whole.
    pub(crate) fn new(
        size: u64,
        chunk: u64,
        state: D3D12_RESOURCE_STATES,
        class: Class,
    ) -> Option<Arc<Sparse>> {
        let host = crate::host::host()?;
        // Streamed geometry on a card with room for it: whole, not mapped. A
        // piece taken or given back is an `UpdateTileMappings` on the graphics
        // queue that the copy queue then waits for
        // (`Host::copies_behind_tiles`), so each one stalls both queues; the
        // profile had 62.6 and 123.8 ms stretches of "a submission sent and
        // not begun, behind a wait for the copy queue" at the moments the
        // title streams a new part of the map in. `pieces` makes the buffer
        // whole when this answers `None`, which is the path a card without
        // tiled resources already takes.
        if class == Class::Geometry
            && crate::perf_flags::geometry_whole()
            && host.adapter_memory() >= crate::perf_flags::GEOMETRY_WHOLE_VRAM
        {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    "streamed geometry: its buffers are whole in the card's memory, not mapped tile by tile (the card \
                     has the room; SCL_GEOMETRY_WHOLE=0 maps them as before)"
                );
            });
            return None;
        }
        if tier(&host.device) < class.tier() || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = round_up_to_chunk(size, chunk)?;
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        let r = {
            let _vt = crate::vramtrace::scope(crate::vramtrace::Site::Reserved);
            unsafe {
                host.device
                    .CreateReservedResource(&desc, state, None, &mut made)
            }
        };
        let Some(resource) = r.as_ref().ok().and(made) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?r.err(), size, "a reserved buffer could not be made: made whole instead (said once)");
            });
            return None;
        };
        let id = {
            let mut r = registry();
            let id = r.next;
            r.next += 1;
            r.buffers.insert(
                id,
                Entry {
                    resource: resource.clone(),
                    chunk,
                    width,
                    class,
                    chunks: BTreeMap::new(),
                    dead: false,
                },
            );
            id
        };
        BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
        RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        Some(Arc::new(Sparse {
            id,
            resource,
            width,
            chunk,
            class,
        }))
    }

    /// The buffer (its width the size asked for, on its chunk).
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// A span of the `len` bytes at `at` (from its start): every chunk they touch counts a user
    /// more, and one with no memory takes a piece of a heap now. `None` (counted, said once)
    /// where a piece cannot be had: nothing is taken. `None` too for bytes past its end (not
    /// reached: its users' ranges lie in it).
    pub(crate) fn span(self: &Arc<Self>, at: u64, len: u64) -> Option<Span> {
        let (first, last) = span_chunks(self.width, self.chunk, at, len)?;
        let host = crate::host::host()?;
        let mut r = registry();
        let Registry {
            buffers, to_map, ..
        } = &mut *r;
        let entry = buffers.get_mut(&self.id)?;
        for c in first..=last {
            if let Some(k) = entry.chunks.get_mut(&c) {
                k.state.used();
                continue;
            }
            match crate::heaps::tiles(
                &host.device,
                crate::heaps::Kind::Card,
                self.class.pool(),
                self.chunk,
            ) {
                Some(tiles) => {
                    entry.chunks.insert(
                        c,
                        Chunk {
                            state: ChunkState::taken(),
                            tiles,
                        },
                    );
                    to_map.insert((self.id, c));
                    HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                }
                None => {
                    if c > first {
                        release(&mut r, self.id, first, c - 1);
                    }
                    REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            bytes = self.chunk,
                            "no heap memory for a chunk of a reserved buffer: what would use it is refused (said once, \
                             counted)"
                        );
                    });
                    return None;
                }
            }
        }
        if !r.to_map.is_empty() {
            URGENT.store(true, Ordering::Release);
        }
        Some(Span {
            sparse: self.clone(),
            first,
            last,
        })
    }
}

impl Drop for Sparse {
    /// Its chunks that are not mapped give their pieces back now; those mapped are mapped to
    /// NULL at the next [`send`], and the buffer goes then. (No span of it is left: each holds
    /// it.)
    fn drop(&mut self) {
        let ended = {
            let mut r = registry();
            let Some(entry) = r.buffers.get_mut(&self.id) else {
                return;
            };
            let before = entry.chunks.len() as u64;
            entry.chunks.retain(|_, k| k.state.mapped);
            let freed = before - entry.chunks.len() as u64;
            HELD[self.class as usize].fetch_sub(freed * self.chunk, Ordering::Relaxed);
            if entry.chunks.is_empty() {
                RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                r.buffers.remove(&self.id).map(|e| e.resource)
            } else {
                entry.dead = true;
                r.dead.push(self.id);
                URGENT.store(true, Ordering::Release);
                None
            }
        };
        // (a submission running now may have used it)
        if let Some(resource) = ended {
            crate::host::retire(resource);
        }
    }
}

impl Span {
    /// Its chunks: the buffer's id, the first and the last.
    pub(crate) fn chunks(&self) -> (u64, u32, u32) {
        (self.sparse.id, self.first, self.last)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

/// Whether pressure shortens streamed geometry's idle grace (`SCL_SPARSE_PRESSURE=0` turns it
/// off).
fn pressure_reclaim() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::envshim::var("SCL_SPARSE_PRESSURE").map_or(true, |v| {
            let v = v.trim();
            v != "0" && !v.eq_ignore_ascii_case("off")
        })
    })
}

/// Whether card-memory pressure reclaims idle geometry early now.
fn pressure_active() -> bool {
    pressure_reclaim() && crate::cardmem::pressure_level() > 0
}

/// How long a mapped chunk of `class` stands idle before it is unmapped.
fn idle_delay(class: Class, pressure: bool) -> u64 {
    if pressure && class == Class::Geometry {
        PRESSURE_IDLE_US
    } else {
        IDLE_US
    }
}

/// The earliest timestamp at which [`send`] has idle work to do, from the deadlines the
/// registry published. Under pressure the geometry deadline can be shorter than
/// [`NEXT_IDLE_US`] when pressure rose after a chunk went idle.
fn next_wake_us(next_idle_us: u64, next_geometry_us: u64, pressure: bool) -> u64 {
    let mut next = next_idle_us;
    if pressure && next_geometry_us != u64::MAX {
        next = next.min(next_geometry_us.saturating_add(PRESSURE_IDLE_US));
    }
    next
}

/// What [`plan_idle`] needs to know about one idle chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdleChunk {
    chunk_bytes: u64,
    state: ChunkState,
}

/// One [`send`]'s idle reclamation plan.
#[derive(Debug, PartialEq, Eq)]
struct IdlePlan {
    /// Idle entries to map to NULL, oldest first.
    due: Vec<(u64, u64, u32)>,
    /// Geometry bytes among `due` when pressure is active.
    geometry_bytes: u64,
    /// Earliest pressure-aware deadline among entries left idle.
    next_idle_us: u64,
    /// Earliest idle time among geometry entries left idle.
    next_geometry_us: u64,
}

impl IdlePlan {
    fn empty() -> Self {
        Self {
            due: Vec::new(),
            geometry_bytes: 0,
            next_idle_us: u64::MAX,
            next_geometry_us: u64::MAX,
        }
    }
}

/// Plans one [`send`]'s idle unmaps: drops stale entries (remapped, still used, dead or
/// missing) at the front of each queue, selects due chunks oldest first, and limits
/// pressure-driven geometry unmaps to `budget` bytes, shared across the sends of one submission
/// ([`begin_submission`]). Without pressure only the due prefix is popped; under pressure the
/// walk stops as soon as the budget is spent, leaving the rest queued in order. The next
/// deadlines describe what stays queued.
fn plan_idle(
    idle: &mut IdleQueues,
    now: u64,
    pressure: bool,
    budget: &mut u64,
    mut look: impl FnMut(u64, u32) -> Option<IdleChunk>,
) -> IdlePlan {
    let mut plan = IdlePlan::empty();
    let mut chosen = BTreeSet::new();

    while let Some(&(at, _, _)) = idle.other.front() {
        if at.saturating_add(IDLE_US) > now {
            break;
        }
        let item @ (at, id, c) = idle.other.pop_front().expect("front checked");
        let Some(chunk) = look(id, c) else {
            continue;
        };
        let state = chunk.state;
        if !state.mapped || state.users > 0 || state.idle_at != Some(at) {
            continue;
        }
        if !chosen.insert((id, c)) {
            continue;
        }
        plan.due.push(item);
    }
    if let Some(&(at, _, _)) = idle.other.front() {
        plan.next_idle_us = plan.next_idle_us.min(at.saturating_add(IDLE_US));
    }

    let delay = idle_delay(Class::Geometry, pressure);
    while let Some(&(at, _, _)) = idle.geometry.front() {
        if at.saturating_add(delay) > now {
            break;
        }
        if pressure && *budget == 0 {
            break;
        }
        let item @ (at, id, c) = idle.geometry.pop_front().expect("front checked");
        let Some(chunk) = look(id, c) else {
            continue;
        };
        let state = chunk.state;
        if !state.mapped || state.users > 0 || state.idle_at != Some(at) {
            continue;
        }
        if !chosen.insert((id, c)) {
            continue;
        }
        if pressure && chunk.chunk_bytes > *budget {
            idle.geometry.push_front(item);
            break;
        }
        if pressure {
            *budget -= chunk.chunk_bytes;
            plan.geometry_bytes = plan.geometry_bytes.saturating_add(chunk.chunk_bytes);
        }
        plan.due.push(item);
    }
    if let Some(&(at, _, _)) = idle.geometry.front() {
        plan.next_geometry_us = at;
        plan.next_idle_us = plan.next_idle_us.min(at.saturating_add(delay));
    }
    plan
}

/// Chunks `first` to `last` of buffer `id` count a user less (under [`SPARSE`]'s lock). One
/// left with none gives its piece back if it is not mapped (nothing on a queue maps it), else
/// stands idle from now.
fn release(r: &mut Registry, id: u64, first: u32, last: u32) {
    let Registry {
        buffers,
        to_map,
        idle,
        ..
    } = r;
    let Some(entry) = buffers.get_mut(&id) else {
        return;
    };
    let now = crate::host::now_us();
    let pressure = pressure_active();
    let (class, chunk_bytes) = (entry.class, entry.chunk);
    for c in first..=last {
        let Some(k) = entry.chunks.get_mut(&c) else {
            continue;
        };
        match k.state.released(now) {
            Released::Held => {}
            Released::Idle(at) => {
                let deadline = at.saturating_add(idle_delay(class, pressure));
                NEXT_IDLE_US.fetch_min(deadline, Ordering::Release);
                if class == Class::Geometry {
                    idle.geometry.push_back((at, id, c));
                    NEXT_GEOMETRY_US.fetch_min(at, Ordering::Release);
                } else {
                    idle.other.push_back((at, id, c));
                }
            }
            Released::Unmapped => {
                entry.chunks.remove(&c);
                to_map.remove(&(id, c));
                HELD[class as usize].fetch_sub(chunk_bytes, Ordering::Relaxed);
            }
        }
    }
}

/// A mapping to send: tiles of `resource` from `tile`, `tiles` of them, to a heap's tiles from
/// the second of `heap`, or to NULL.
struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

/// The buffers' queue operations, ahead of the lists of the submission being prepared
/// (`Host::submit`, under the submission lock): every taken chunk mapped; every chunk idle for
/// [`IDLE_US`] ([`PRESSURE_IDLE_US`] for geometry under card-memory pressure, oldest first
/// and at most [`PRESSURE_BATCH_BYTES`] per submission, shared by its sends), and every mapped
/// chunk of a buffer that ended, mapped to NULL, its piece going back once this submission has
/// finished (and an ended buffer with it).
pub(crate) fn send(host: &crate::host::Host) {
    let pressure = pressure_active();
    let mut budget = SUBMISSION_PRESSURE_BYTES.load(Ordering::Acquire);
    let urgent = URGENT.load(Ordering::Acquire);
    let now = if urgent {
        crate::host::now_us()
    } else {
        let next = next_wake_us(
            NEXT_IDLE_US.load(Ordering::Acquire),
            NEXT_GEOMETRY_US.load(Ordering::Acquire),
            pressure,
        );
        if next == u64::MAX {
            return;
        }
        let now = crate::host::now_us();
        if now < next {
            return;
        }
        now
    };
    let (mut maps, mut unmaps) = (Vec::new(), Vec::new());
    // Whether any mapping or unmapping is of the pieces' buffers, which the copy queue writes.
    let mut geometry_any = false;
    let mut back: Vec<crate::heaps::Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut r = registry();
        let Registry {
            buffers,
            to_map,
            idle,
            dead,
            ..
        } = &mut *r;
        for (id, c) in std::mem::take(to_map) {
            let Some(e) = buffers.get_mut(&id) else {
                continue;
            };
            let Some(k) = e.chunks.get_mut(&c) else {
                continue;
            };
            if k.state.mapped {
                continue;
            }
            k.state.mapped = true;
            geometry_any |= e.class == Class::Geometry;
            let tiles = (e.chunk / TILE) as u32;
            maps.push(Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((k.tiles.heap().clone(), (k.tiles.at() / TILE) as u32)),
            });
            MAPPED[e.class as usize].fetch_add(1, Ordering::Relaxed);
            MAPS[e.class as usize].fetch_add(1, Ordering::Relaxed);
        }
        let plan = {
            let look = |id, c| {
                let e = buffers.get(&id).filter(|e| !e.dead)?;
                let k = e.chunks.get(&c)?;
                Some(IdleChunk {
                    chunk_bytes: e.chunk,
                    state: k.state,
                })
            };
            plan_idle(idle, now, pressure, &mut budget, look)
        };
        SUBMISSION_PRESSURE_BYTES.store(budget, Ordering::Release);
        let IdlePlan {
            due,
            next_idle_us,
            next_geometry_us,
            ..
        } = plan;
        for (at, id, c) in due {
            let Some(e) = buffers.get_mut(&id).filter(|e| !e.dead) else {
                continue;
            };
            let valid = e.chunks.get(&c).is_some_and(|k| {
                k.state.mapped && k.state.users == 0 && k.state.idle_at == Some(at)
            });
            if !valid {
                continue;
            }
            let Some(k) = e.chunks.remove(&c) else {
                continue;
            };
            geometry_any |= e.class == Class::Geometry;
            let tiles = (e.chunk / TILE) as u32;
            unmaps.push(Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: None,
            });
            back.push(k.tiles);
            let class = e.class as usize;
            MAPPED[class].fetch_sub(1, Ordering::Relaxed);
            UNMAPS[class].fetch_add(1, Ordering::Relaxed);
            HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
        }
        for id in std::mem::take(dead) {
            let Some(e) = buffers.remove(&id) else {
                continue;
            };
            geometry_any |= e.class == Class::Geometry;
            let (tiles, class) = ((e.chunk / TILE) as u32, e.class as usize);
            for (c, k) in e.chunks {
                unmaps.push(Op {
                    resource: e.resource.clone(),
                    tile: c * tiles,
                    tiles,
                    heap: None,
                });
                back.push(k.tiles);
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
            RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
            BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            ended.push(e.resource);
        }
        URGENT.store(!to_map.is_empty() || !dead.is_empty(), Ordering::Release);
        NEXT_IDLE_US.store(next_idle_us, Ordering::Release);
        NEXT_GEOMETRY_US.store(next_geometry_us, Ordering::Release);
    }
    // The copy queue writes other chunks of the pieces' buffers while the graphics queue maps
    // or unmaps theirs. D3D12's debug layer calls a mapping of a resource while another queue
    // has writes to it in the air a race (message 1047; issue 698 saw 41 of them before a
    // page fault on an RX 9070 XT): the graphics queue goes behind the copies sent so far
    // first. The copy queue only waits for mappings signalled before this, so neither waits
    // for the other. `SCL_TILES_AFTER_COPIES=0` leaves it out.
    let steps = tile_steps(
        !maps.is_empty(),
        !unmaps.is_empty(),
        geometry_any,
        tiles_after_copies(),
    );
    for step in steps {
        match step {
            TileStep::BehindCopies => host.tiles_behind_copies(),
            TileStep::Unmap => host.tiles_send(true, |queue| update(queue, &mut unmaps)),
            TileStep::Map => host.tiles_send(false, |queue| update(queue, &mut maps)),
            TileStep::GeometrySent => host.geometry_tiles_sent(),
        }
    }
    // The buffers before their pieces: no buffer left maps a piece given back.
    if !back.is_empty() || !ended.is_empty() {
        crate::host::retire((ended, back));
    }
}

/// One queue operation of [`send`], in the order it is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TileStep {
    /// The graphics queue goes behind copies sent so far.
    BehindCopies,
    /// Unmapped chunks are mapped to NULL.
    Unmap,
    /// Taken chunks are mapped to their pieces.
    Map,
    /// The pieces' tile mappings' fence is signalled for the copy queue.
    GeometrySent,
}

/// The queue operations [`send`] must run, in order. Copies already sent precede tile
/// operations of the pieces' buffers, unmaps precede maps, and geometry's fence follows any
/// mapping or unmapping of theirs (module comment).
fn tile_steps(maps: bool, unmaps: bool, geometry_any: bool, after_copies: bool) -> Vec<TileStep> {
    let mut steps = Vec::new();
    let tile_ops = maps || unmaps;
    if geometry_any && tile_ops && after_copies {
        steps.push(TileStep::BehindCopies);
    }
    if unmaps {
        steps.push(TileStep::Unmap);
    }
    if maps {
        steps.push(TileStep::Map);
    }
    if geometry_any && tile_ops {
        steps.push(TileStep::GeometrySent);
    }
    steps
}

/// Whether the pieces' mappings go behind the copy queue's writes ([`send`]): on unless
/// `SCL_TILES_AFTER_COPIES=0`.
fn tiles_after_copies() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::envshim::var("SCL_TILES_AFTER_COPIES").map_or(true, |v| v.trim() != "0")
    })
}

/// A coalesced tile run within one `(resource, heap)` `UpdateTileMappings` batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TileRun {
    tile: u32,
    tiles: u32,
    heap_tile: Option<u32>,
}

/// Coalesces adjacent contiguous tile runs sorted by `tile` within one `(resource, heap)` group.
fn coalesce_runs(sorted: impl IntoIterator<Item = TileRun>) -> Vec<TileRun> {
    let mut out: Vec<TileRun> = Vec::new();
    for run in sorted {
        if let Some(prev) = out.last_mut()
            && prev.tile.checked_add(prev.tiles) == Some(run.tile)
            && let Some(merged_tiles) = prev.tiles.checked_add(run.tiles)
        {
            let heap_contiguous = match (prev.heap_tile, run.heap_tile) {
                (None, None) => true,
                (Some(a), Some(b)) => a.checked_add(prev.tiles) == Some(b),
                _ => false,
            };
            if heap_contiguous {
                prev.tiles = merged_tiles;
                continue;
            }
        }
        out.push(run);
    }
    out
}

/// `ops` on `queue`: one `UpdateTileMappings` a buffer and heap (to NULL: a buffer),
/// with contiguous tile runs coalesced into fewer regions/ranges.
fn update(queue: &ID3D12CommandQueue, ops: &mut [Op]) {
    let group_key = |o: &Op| {
        (
            o.resource.as_raw() as usize,
            o.heap.as_ref().map_or(0, |h| h.0.as_raw() as usize),
        )
    };
    ops.sort_by_key(|o| (group_key(o), o.tile));
    for group in ops.chunk_by(|a, b| group_key(a) == group_key(b)) {
        let runs = coalesce_runs(group.iter().map(|o| TileRun {
            tile: o.tile,
            tiles: o.tiles,
            heap_tile: o.heap.as_ref().map(|h| h.1),
        }));
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> = runs
            .iter()
            .map(|r| D3D12_TILED_RESOURCE_COORDINATE {
                X: r.tile,
                Y: 0,
                Z: 0,
                Subresource: 0,
            })
            .collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> = runs
            .iter()
            .map(|r| D3D12_TILE_REGION_SIZE {
                NumTiles: r.tiles,
                UseBox: false.into(),
                ..Default::default()
            })
            .collect();
        let flag = if group[0].heap.is_some() {
            D3D12_TILE_RANGE_FLAG_NONE
        } else {
            D3D12_TILE_RANGE_FLAG_NULL
        };
        let flags: Vec<D3D12_TILE_RANGE_FLAGS> = vec![flag; runs.len()];
        let offsets: Vec<u32> = runs.iter().map(|r| r.heap_tile.unwrap_or(0)).collect();
        let counts: Vec<u32> = runs.iter().map(|r| r.tiles).collect();
        let n = runs.len() as u32;
        // SAFETY: our queue, a live reserved buffer and heap; arrays of `n` each; the regions lie
        // in the buffer and the heap ranges in the heap (pieces of it).
        {
            let _vt = crate::vramtrace::scope(crate::vramtrace::Site::TileMapping);
            unsafe {
                queue.UpdateTileMappings(
                    &group[0].resource,
                    n,
                    Some(coords.as_ptr()),
                    Some(sizes.as_ptr()),
                    group[0].heap.as_ref().map(|h| &h.0),
                    n,
                    Some(flags.as_ptr()),
                    Some(offsets.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
        }
    }
}

/// A class's counts for the ray-tracing report.
#[cfg(feature = "diagnostics")]
pub(crate) struct Counts {
    /// The device's tiled resources tier (0: none, or not asked yet).
    pub(crate) tier: i32,
    /// Reserved buffers alive, their bytes, bytes with memory (chunks taken or mapped), chunks
    /// mapped.
    pub(crate) buffers: u64,
    pub(crate) reserved: u64,
    pub(crate) held: u64,
    pub(crate) mapped: u64,
    /// Since the start: buffers made whole in place of reserved ones, spans refused for want
    /// of heap memory.
    pub(crate) whole: u64,
    pub(crate) refused: u64,
    /// Since the last report: chunks mapped, unmapped.
    pub(crate) maps: u64,
    pub(crate) unmaps: u64,
}

/// [`Counts`] of `class` (the report takes those since the last).
#[cfg(feature = "diagnostics")]
pub(crate) fn counts(class: Class) -> Counts {
    let i = class as usize;
    let get = |a: &[AtomicU64; CLASSES]| a[i].load(Ordering::Relaxed);
    Counts {
        tier: TIER.load(Ordering::Relaxed).max(0),
        buffers: get(&BUFFERS),
        reserved: get(&RESERVED),
        held: get(&HELD),
        mapped: get(&MAPPED),
        whole: get(&WHOLE),
        refused: get(&REFUSED),
        maps: MAPS[i].swap(0, Ordering::Relaxed),
        unmaps: UNMAPS[i].swap(0, Ordering::Relaxed),
    }
}

#[cfg(test)]
mod span_tests {
    use super::{round_up_to_chunk, span_chunks};

    #[test]
    fn rounds_nonempty_width_without_overflow() {
        assert_eq!(round_up_to_chunk(0, 4), Some(4));
        assert_eq!(round_up_to_chunk(4, 4), Some(4));
        assert_eq!(round_up_to_chunk(5, 4), Some(8));
        assert_eq!(round_up_to_chunk(u64::MAX, 4), None);
        assert_eq!(round_up_to_chunk(1, 0), None);
    }

    #[test]
    fn span_uses_one_byte_for_zero_length_and_clamps_to_width() {
        assert_eq!(span_chunks(16, 4, 3, 0), Some((0, 0)));
        assert_eq!(span_chunks(16, 4, 3, 2), Some((0, 1)));
        assert_eq!(span_chunks(16, 4, 12, 100), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 16, 1), None);
    }

    #[test]
    fn overflowing_span_end_saturates_at_buffer_end() {
        assert_eq!(span_chunks(16, 4, 15, u64::MAX), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 8, u64::MAX), Some((2, 3)));
    }
}

#[cfg(test)]
mod pressure_tests {
    use super::{
        ChunkState, IDLE_US, IdleChunk, IdlePlan, IdleQueues, PRESSURE_BATCH_BYTES,
        PRESSURE_IDLE_US, Released, TileStep, next_wake_us, plan_idle, tile_steps,
    };
    use std::cell::Cell;
    use std::collections::BTreeMap;

    struct Fake {
        buffers: BTreeMap<u64, u64>,
        chunks: BTreeMap<(u64, u32), ChunkState>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                buffers: BTreeMap::new(),
                chunks: BTreeMap::new(),
            }
        }

        fn add(&mut self, id: u64, chunk_bytes: u64, c: u32, state: ChunkState) {
            self.buffers.insert(id, chunk_bytes);
            self.chunks.insert((id, c), state);
        }

        fn set(&mut self, id: u64, c: u32, state: ChunkState) {
            self.chunks.insert((id, c), state);
        }

        fn remove(&mut self, id: u64, c: u32) {
            self.chunks.remove(&(id, c));
        }

        fn plan_counted(
            &self,
            idle: &mut IdleQueues,
            now: u64,
            pressure: bool,
            budget: &mut u64,
        ) -> (IdlePlan, usize) {
            let calls = Cell::new(0usize);
            let plan = plan_idle(idle, now, pressure, budget, |id, c| {
                calls.set(calls.get() + 1);
                let &chunk_bytes = self.buffers.get(&id)?;
                let &state = self.chunks.get(&(id, c))?;
                Some(IdleChunk { chunk_bytes, state })
            });
            (plan, calls.get())
        }

        fn plan(
            &self,
            idle: &mut IdleQueues,
            now: u64,
            pressure: bool,
            budget: &mut u64,
        ) -> IdlePlan {
            self.plan_counted(idle, now, pressure, budget).0
        }
    }

    fn idle_state(mapped: bool, users: u32, idle_at: Option<u64>) -> ChunkState {
        ChunkState {
            users,
            mapped,
            idle_at,
        }
    }

    fn idle_queues() -> IdleQueues {
        IdleQueues::new()
    }

    #[test]
    fn geometry_keeps_thirty_second_grace_without_pressure() {
        let mut fake = Fake::new();
        fake.add(1, 4 << 20, 0, idle_state(true, 0, Some(0)));
        let mut idle = idle_queues();
        idle.geometry.push_back((0, 1, 0));
        let mut budget = PRESSURE_BATCH_BYTES;
        let plan = fake.plan(&mut idle, IDLE_US - 1, false, &mut budget);
        assert!(
            plan.due.is_empty(),
            "geometry must not unmap before the normal 30 s grace"
        );
        assert_eq!(
            plan.next_idle_us, IDLE_US,
            "the next idle wake is at the normal deadline"
        );
        assert_eq!(
            plan.next_geometry_us, 0,
            "the geometry release time stays available for a pressure rise"
        );
        assert_eq!(idle.geometry.len(), 1, "the not-yet-due entry stays queued");
        let plan = fake.plan(&mut idle, IDLE_US, false, &mut budget);
        assert_eq!(
            plan.due,
            vec![(0, 1, 0)],
            "geometry unmaps at the normal 30 s threshold"
        );
        assert_eq!(
            plan.geometry_bytes, 0,
            "without pressure geometry unmaps are not counted against the pressure batch"
        );
        assert_eq!(plan.next_idle_us, u64::MAX);
        assert!(
            idle.geometry.is_empty(),
            "the reclaimed entry leaves the idle queue"
        );
        assert_eq!(
            budget, PRESSURE_BATCH_BYTES,
            "without pressure the submission budget is untouched"
        );
    }

    #[test]
    fn geometry_reclaims_at_five_hundred_ms_under_pressure() {
        assert_eq!(PRESSURE_IDLE_US, 500_000);
        let mut fake = Fake::new();
        fake.add(1, 4 << 20, 0, idle_state(true, 0, Some(0)));
        let mut idle = idle_queues();
        idle.geometry.push_back((0, 1, 0));
        let mut budget = PRESSURE_BATCH_BYTES;
        let plan = fake.plan(&mut idle, PRESSURE_IDLE_US - 1, true, &mut budget);
        assert!(
            plan.due.is_empty(),
            "geometry must not unmap before the 500 ms pressure grace"
        );
        assert_eq!(
            plan.next_idle_us, PRESSURE_IDLE_US,
            "the next wake uses the pressure deadline"
        );
        let plan = fake.plan(&mut idle, PRESSURE_IDLE_US, true, &mut budget);
        assert_eq!(
            plan.due,
            vec![(0, 1, 0)],
            "geometry unmaps at the 500 ms pressure threshold"
        );
        assert_eq!(plan.geometry_bytes, 4 << 20);
        assert_eq!(plan.next_idle_us, u64::MAX);
    }

    #[test]
    fn pressure_only_reclaims_unused_geometry_chunks() {
        let mut fake = Fake::new();
        fake.add(1, 4 << 20, 0, idle_state(true, 1, Some(0)));
        fake.add(2, 64 << 10, 0, idle_state(true, 0, Some(0)));
        fake.add(3, 64 << 10, 0, idle_state(true, 0, Some(0)));
        let mut idle = idle_queues();
        idle.geometry.push_back((0, 1, 0));
        idle.other.push_back((0, 2, 0));
        idle.other.push_back((0, 3, 0));
        let mut budget = PRESSURE_BATCH_BYTES;
        let plan = fake.plan(&mut idle, PRESSURE_IDLE_US, true, &mut budget);
        assert!(
            plan.due.is_empty(),
            "used geometry and ray-tracing classes must not be reclaimed early"
        );
        assert_eq!(
            plan.next_geometry_us,
            u64::MAX,
            "used geometry is not an idle geometry candidate"
        );
        assert_eq!(
            plan.next_idle_us, IDLE_US,
            "positions and structures keep their 30 s deadline"
        );
        assert!(
            idle.geometry.is_empty(),
            "the stale used-geometry entry is dropped"
        );
        assert_eq!(
            idle.other.len(),
            2,
            "ray-tracing entries stay queued until their deadline"
        );
        let plan = fake.plan(&mut idle, IDLE_US, true, &mut budget);
        assert_eq!(
            plan.due,
            vec![(0, 2, 0), (0, 3, 0)],
            "ray tracing still unmaps at its normal 30 s deadline"
        );
        assert_eq!(plan.geometry_bytes, 0);
    }

    #[test]
    fn pressure_reclaims_oldest_geometry_first_and_caps_each_submission() {
        let mut fake = Fake::new();
        let mut idle = idle_queues();
        let chunk = 4 << 20;
        for i in 0..10u64 {
            let at = i * 10_000;
            fake.add(i + 1, chunk, 0, idle_state(true, 0, Some(at)));
            idle.geometry.push_back((at, i + 1, 0));
        }
        let now = PRESSURE_IDLE_US + 1_000_000;
        let mut budget = PRESSURE_BATCH_BYTES;
        let plan = fake.plan(&mut idle, now, true, &mut budget);
        let expected: Vec<_> = (0..8u64).map(|i| (i * 10_000, i + 1, 0)).collect();
        assert_eq!(
            plan.due, expected,
            "geometry chunks are selected oldest first, capped at 32 MiB per submission"
        );
        assert_eq!(plan.geometry_bytes, PRESSURE_BATCH_BYTES);
        assert_eq!(
            budget, 0,
            "the first send spends the whole 32 MiB pressure budget"
        );
        assert_eq!(
            idle.geometry.len(),
            2,
            "chunks past the cap stay queued for the next submission"
        );
        assert!(
            plan.next_idle_us <= now,
            "the next send is due immediately while capped chunks remain"
        );
        for &(_, id, c) in &plan.due {
            fake.remove(id, c);
        }
        let same_submission = fake.plan(&mut idle, now + 1, true, &mut budget);
        assert!(
            same_submission.due.is_empty(),
            "the second send of the same submission must not exceed the shared 32 MiB cap"
        );
        assert_eq!(same_submission.geometry_bytes, 0);
        assert_eq!(
            budget, 0,
            "the shared budget stays exhausted across both sends"
        );
        assert_eq!(
            idle.geometry.len(),
            2,
            "chunks over the shared cap wait for the next submission"
        );
        budget = PRESSURE_BATCH_BYTES;
        let next = fake.plan(&mut idle, now + 2, true, &mut budget);
        let expected_next: Vec<_> = (8..10u64).map(|i| (i * 10_000, i + 1, 0)).collect();
        assert_eq!(
            next.due, expected_next,
            "the next submission continues from the oldest remaining chunks"
        );
        assert_eq!(next.geometry_bytes, 8 << 20);
        assert_eq!(budget, 24 << 20);
        assert_eq!(next.next_idle_us, u64::MAX);
    }

    #[test]
    fn pressure_budget_is_shared_between_the_two_sends_of_a_submission() {
        let mut fake = Fake::new();
        let mut idle = idle_queues();
        let chunk = 4 << 20;
        for i in 0..10u64 {
            let at = if i < 5 { 0 } else { 1_000_000 };
            fake.add(i + 1, chunk, 0, idle_state(true, 0, Some(at)));
            idle.geometry.push_back((at, i + 1, 0));
        }
        let mut budget = PRESSURE_BATCH_BYTES;
        let first = fake.plan(&mut idle, 600_000, true, &mut budget);
        assert_eq!(
            first.due,
            vec![(0, 1, 0), (0, 2, 0), (0, 3, 0), (0, 4, 0), (0, 5, 0)],
            "the first send reclaims the due geometry chunks"
        );
        assert_eq!(first.geometry_bytes, 20 << 20);
        assert_eq!(
            budget,
            12 << 20,
            "the first send leaves only the unused 12 MiB of the submission budget"
        );
        for &(_, id, c) in &first.due {
            fake.remove(id, c);
        }
        let second = fake.plan(&mut idle, 2_000_000, true, &mut budget);
        assert_eq!(
            second.due,
            vec![(1_000_000, 6, 0), (1_000_000, 7, 0), (1_000_000, 8, 0)],
            "the second send may reclaim only the 12 MiB left by the first send"
        );
        assert_eq!(second.geometry_bytes, 12 << 20);
        assert_eq!(
            budget, 0,
            "both sends together spend exactly the 32 MiB submission budget"
        );
        assert_eq!(
            idle.geometry.len(),
            2,
            "the chunks over the shared budget wait for the next submission"
        );
        budget = PRESSURE_BATCH_BYTES;
        let next = fake.plan(&mut idle, 2_000_001, true, &mut budget);
        assert_eq!(
            next.due,
            vec![(1_000_000, 9, 0), (1_000_000, 10, 0)],
            "the next submission gets a fresh 32 MiB budget"
        );
    }

    #[test]
    fn new_span_cancels_old_deadline_and_release_restarts_pressure_grace() {
        let mut state = idle_state(true, 0, Some(0));
        state.used();
        assert_eq!(state.users, 1);
        assert_eq!(
            state.idle_at, None,
            "a new span cancels the old idle deadline"
        );
        let mut fake = Fake::new();
        fake.add(5, 4 << 20, 1, state);
        let mut idle = idle_queues();
        idle.geometry.push_back((0, 5, 1));
        let mut budget = PRESSURE_BATCH_BYTES;
        let plan = fake.plan(&mut idle, PRESSURE_IDLE_US + 1, true, &mut budget);
        assert!(
            plan.due.is_empty(),
            "a remapped chunk must not be unmapped at its old deadline"
        );
        assert!(idle.geometry.is_empty(), "the stale entry is dropped");

        let released_at = 2_000_000;
        assert_eq!(state.released(released_at), Released::Idle(released_at));
        fake.set(5, 1, state);
        idle.geometry.push_back((released_at, 5, 1));
        let plan = fake.plan(
            &mut idle,
            released_at + PRESSURE_IDLE_US - 1,
            true,
            &mut budget,
        );
        assert!(
            plan.due.is_empty(),
            "the new release starts a fresh 500 ms pressure grace"
        );
        assert_eq!(plan.next_idle_us, released_at + PRESSURE_IDLE_US);
        assert_eq!(plan.next_geometry_us, released_at);
        let plan = fake.plan(&mut idle, released_at + PRESSURE_IDLE_US, true, &mut budget);
        assert_eq!(plan.due, vec![(released_at, 5, 1)]);
    }

    #[test]
    fn held_chunk_does_not_become_idle_until_last_user_releases() {
        let mut state = idle_state(true, 1, None);
        state.used();
        assert_eq!(state.users, 2);
        assert_eq!(state.released(10), Released::Held);
        assert_eq!(state.idle_at, None);
        assert_eq!(state.released(20), Released::Idle(20));
    }

    #[test]
    fn idle_chunk_is_selected_once_and_never_twice() {
        let mut fake = Fake::new();
        fake.add(7, 4 << 20, 0, idle_state(true, 0, Some(0)));
        fake.add(8, 4 << 20, 0, idle_state(true, 0, Some(2_500_000)));
        let mut idle = idle_queues();
        idle.geometry
            .extend([(0, 7, 0), (0, 7, 0), (0, 8, 0), (2_500_000, 8, 0)]);
        let mut budget = PRESSURE_BATCH_BYTES;
        let plan = fake.plan(&mut idle, 3_000_000, true, &mut budget);
        assert_eq!(
            plan.due,
            vec![(0, 7, 0), (2_500_000, 8, 0)],
            "duplicate and stale entries never produce a second operation"
        );
        assert_eq!(
            plan.geometry_bytes,
            8 << 20,
            "a duplicate does not consume the batch cap twice"
        );
        assert!(idle.geometry.is_empty());
        for &(_, id, c) in &plan.due {
            fake.remove(id, c);
        }
        let again = fake.plan(&mut idle, 3_000_001, true, &mut budget);
        assert!(
            again.due.is_empty(),
            "a second send does not repeat an already reclaimed chunk"
        );
    }

    #[test]
    fn without_pressure_only_walks_due_entries() {
        let mut fake = Fake::new();
        let mut idle = idle_queues();
        fake.add(1, 4 << 20, 0, idle_state(true, 0, Some(0)));
        idle.geometry.push_back((0, 1, 0));
        for i in 1..100u64 {
            let at = i * 1_000;
            fake.add(i + 1, 4 << 20, 0, idle_state(true, 0, Some(at)));
            idle.geometry.push_back((at, i + 1, 0));
        }
        let mut budget = PRESSURE_BATCH_BYTES;
        let (plan, calls) = fake.plan_counted(&mut idle, IDLE_US, false, &mut budget);
        assert_eq!(plan.due, vec![(0, 1, 0)]);
        assert_eq!(
            calls, 1,
            "without pressure planning must not walk entries that are not due"
        );
        assert_eq!(
            idle.geometry.len(),
            99,
            "entries after the due prefix stay queued in order"
        );
        assert_eq!(plan.next_geometry_us, 1_000);
        assert_eq!(plan.next_idle_us, IDLE_US + 1_000);
    }

    #[test]
    fn pressure_stops_walking_once_budget_is_spent() {
        let mut fake = Fake::new();
        let mut idle = idle_queues();
        for i in 0..100u64 {
            let at = i * 1_000;
            fake.add(i + 1, 4 << 20, 0, idle_state(true, 0, Some(at)));
            idle.geometry.push_back((at, i + 1, 0));
        }
        let now = PRESSURE_IDLE_US + 1_000_000;
        let mut budget = PRESSURE_BATCH_BYTES;
        let (plan, calls) = fake.plan_counted(&mut idle, now, true, &mut budget);
        assert_eq!(plan.due.len(), 8);
        assert_eq!(plan.geometry_bytes, PRESSURE_BATCH_BYTES);
        assert_eq!(budget, 0);
        assert_eq!(
            calls, 8,
            "under pressure planning must stop at the 32 MiB cap without walking later entries"
        );
        assert_eq!(
            idle.geometry.len(),
            92,
            "chunks past the budget stay queued for the next submission"
        );
        assert_eq!(plan.next_geometry_us, 8_000);
        assert!(plan.next_idle_us <= now);
    }

    #[test]
    fn next_wake_uses_pressure_geometry_deadline_after_pressure_rise() {
        assert_eq!(next_wake_us(u64::MAX, u64::MAX, true), u64::MAX);
        assert_eq!(next_wake_us(IDLE_US, 0, false), IDLE_US);
        assert_eq!(
            next_wake_us(IDLE_US, 0, true),
            PRESSURE_IDLE_US,
            "pressure must wake at the shorter geometry deadline even if NEXT_IDLE_US is 30 s out"
        );
        assert_eq!(next_wake_us(100, 0, true), 100);
        assert_eq!(next_wake_us(u64::MAX, 5, true), 5 + PRESSURE_IDLE_US);
    }

    #[test]
    fn send_keeps_existing_copy_unmap_map_geometry_order() {
        use TileStep::*;
        assert_eq!(
            tile_steps(true, true, true, true),
            vec![BehindCopies, Unmap, Map, GeometrySent],
            "copies are ordered before tile ops, unmaps before maps, geometry fence last"
        );
        assert_eq!(
            tile_steps(true, false, true, true),
            vec![BehindCopies, Map, GeometrySent]
        );
        assert_eq!(
            tile_steps(false, true, true, true),
            vec![BehindCopies, Unmap, GeometrySent],
            "unmapping geometry alone must still signal the fence for the copy queue"
        );
        assert_eq!(
            tile_steps(true, true, false, true),
            vec![Unmap, Map],
            "ray-tracing tile operations need no copy ordering or geometry fence"
        );
        assert_eq!(
            tile_steps(true, true, true, false),
            vec![Unmap, Map, GeometrySent]
        );
        assert_eq!(
            tile_steps(false, true, true, false),
            vec![Unmap, GeometrySent],
            "unmapping geometry alone still signals its fence when not going behind copies"
        );
        assert_eq!(tile_steps(false, false, false, true), vec![]);
    }
}

#[cfg(test)]
mod tests {
    use super::{TileRun, coalesce_runs};

    #[test]
    fn coalesce_contiguous_mapped_and_null_runs() {
        let null_runs = coalesce_runs([
            TileRun {
                tile: 0,
                tiles: 16,
                heap_tile: None,
            },
            TileRun {
                tile: 16,
                tiles: 16,
                heap_tile: None,
            },
            TileRun {
                tile: 48,
                tiles: 16,
                heap_tile: None,
            },
            TileRun {
                tile: 64,
                tiles: 16,
                heap_tile: None,
            },
        ]);
        assert_eq!(
            null_runs,
            vec![
                TileRun {
                    tile: 0,
                    tiles: 32,
                    heap_tile: None
                },
                TileRun {
                    tile: 48,
                    tiles: 32,
                    heap_tile: None
                },
            ]
        );

        let mapped_runs = coalesce_runs([
            TileRun {
                tile: 0,
                tiles: 16,
                heap_tile: Some(100),
            },
            TileRun {
                tile: 16,
                tiles: 16,
                heap_tile: Some(116),
            },
            // Resource contiguous, heap NOT contiguous -> must NOT merge
            TileRun {
                tile: 32,
                tiles: 16,
                heap_tile: Some(200),
            },
            TileRun {
                tile: 48,
                tiles: 16,
                heap_tile: Some(216),
            },
        ]);
        assert_eq!(
            mapped_runs,
            vec![
                TileRun {
                    tile: 0,
                    tiles: 32,
                    heap_tile: Some(100)
                },
                TileRun {
                    tile: 32,
                    tiles: 32,
                    heap_tile: Some(200)
                },
            ]
        );
    }
}
