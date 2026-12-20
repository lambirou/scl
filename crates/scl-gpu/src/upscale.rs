//! AMD FSR in place of the title's FidelityFX upscaler (on by default;
//! `SCL_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/scl` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of ours
//! running AMD's runtime ([crate::fsr]). Only AMD RDNA 2 or newer cards on
//! Windows are supported.
//!
//! Which upscaler answers (the title's own or FSR), and at what part of the
//! output size the title renders for FSR, is asked for at any time
//! ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up where
//! the title takes up its own settings: at its start and at its frame reset.
//! Every reset destroys the title's FidelityFX context and makes it again (its
//! callback 18, "FidelityFX upscaler (FSR)"). The reset's callback that sets
//! those sizes is detoured ([`resetting`]) and what is asked is taken there.
//! A change asks the title for the reset by the request its own settings raise,
//! on the title's render thread as it begins a frame ([`render_frame_begins`]).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::object::This;

/// The title's upscaler is answered by FSR where the host has it
/// (checked when the title loads; otherwise the title keeps its own).
/// `SCL_UPSCALER=off` leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::envshim::var("SCL_UPSCALER").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off"))
    })
}

/// The upscalers: the title's own (TAA2), FSR.
pub const OWN: u32 = 0;
pub const FSR: u32 = 2;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(0x3F00_0000);

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

/// Why FSR cannot answer in this run.
static MISSING: OnceLock<String> = OnceLock::new();

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why FSR does not answer in this run.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Both sides of the title's render size are multiples of this: it makes
/// targets of a half, a quarter and a sixteenth of the size rounding down
/// and counts the 16-pixel tiles they hold rounding up.
const GRID: i32 = 16;

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

/// The upscaler asked for, as it can answer: the default is FSR where it is
/// ready, else the title's own; FSR asked but not ready leaves the title's
/// own ([`status`] says why).
fn asked_upscaler() -> u32 {
    match ASKED_UPSCALER.load(Relaxed) {
        DEFAULT => {
            if crate::fsr::ready() {
                FSR
            } else {
                OWN
            }
        }
        FSR if crate::fsr::ready() => FSR,
        _ => OWN,
    }
}

fn asked_for() -> u64 {
    u64::from(ASKED_SCALE.load(Relaxed)) | u64::from(asked_upscaler()) << UPSCALER_SHIFT
}

/// Asks for an upscaler: [`OWN`] or [`FSR`]; `None` (or any other number)
/// for the default. From any thread, taken at the title's frame reset.
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | FSR)).unwrap_or(DEFAULT);
    ASKED_UPSCALER.store(which, Relaxed);
}

/// FSR cannot answer in this run: why, for [`status`].
pub fn missing(_upscaler: u32, why: &str) {
    let _ = MISSING.set(why.to_owned());
}

/// Asks for a render size of `scale` of the output size (to the title's
/// grid: [`render_size`]); from any thread, taken at the title's frame
/// reset.
pub fn ask_scale(scale: f64) {
    ASKED_SCALE.store((scale as f32).to_bits(), Relaxed);
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// FSR cannot answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why it is not there, or when what
/// is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return scl_core::i18n::format("status.not_there", &[why]);
    }
    let mut said = Vec::new();
    let asked = ASKED_UPSCALER.load(Relaxed);
    if asked == FSR && !crate::fsr::ready() {
        let why = MISSING
            .get()
            .map(String::as_str)
            .unwrap_or_else(|| scl_core::i18n::text("status.not_readied"));
        said.push(scl_core::i18n::format(
            "status.upscaler_missing",
            &[&"FSR", &why],
        ));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            let key = if live() {
                "status.waits_frame_reset"
            } else {
                "status.taken_next_start"
            };
            said.push(scl_core::i18n::text(key).to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN {
            asked_for()
        } else {
            taken
        }) {
            FSR => said.push(match crate::fsr::version() {
                Some(v) => scl_core::i18n::format("status.fsr_version_answers", &[&v]),
                None => scl_core::i18n::text("status.fsr_answers").to_owned(),
            }),
            _ => {}
        },
    }
    said.join(" ")
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test, and at every frame until the reset has taken it.
pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && taken != asked_for() {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`] or [`FSR`].
pub(crate) fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

/// For the performance panel: [`upscaler`], but [`OWN`] in a run where FSR
/// cannot answer ([`not_used`]).
pub(crate) fn told() -> u32 {
    if NOT_USED.get().is_some() {
        OWN
    } else {
        upscaler()
    }
}

/// FSR answers as the title was last told, or as asked before it was told
/// anything (for the settings menu).
pub(crate) fn on() -> bool {
    upscaler() != OWN
}

/// Whether an external PC upscaler (FSR or DittoSR) is enabled and ready to
/// answer instead of the title's built-in temporal upscaler.
pub fn external_active() -> bool {
    NOT_USED.get().is_none() && upscaler_of(asked_for()) != OWN
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    crate::slotfree::frame_reset();
    let asked = asked_for();
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = if upscaler_of(asked) == FSR {
                "FSR"
            } else {
                "the title's own"
            },
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
}

/// FSR answers in place of the title's own upscaler (for the detour of its
/// pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    upscaler_of(taken()) != OWN
}

/// The render size on the path FSR answers for an output of `width` x
/// `height`: each side the scale taken of the output's, to the nearest line
/// of the title's grid ([`GRID`]) that is not past the output's.
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let scale = f64::from(f32::from_bits(taken() as u32));
    render_size_for(width, height, scale)
}

/// [`render_size`] for a scale, without reading the state of the run.
fn render_size_for(width: i32, height: i32, scale: f64) -> (i32, i32) {
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(
            picked,
            answered,
            "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by FSR"
        );
    }
}

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    /// The runtime's side ([`crate::fsr`]).
    fsr: crate::fsr::Context,
}

/// Since the last report: dispatches, by kind, and sizes.
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static LAST_KIND: AtomicU32 = AtomicU32::new(OWN);
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// For the performance panel: the dispatches so far, the upscaler of the
/// last, and its render width and height, then its output width and height
/// (0 before the first).
pub(crate) fn last_upscale() -> (u64, u32, [u32; 4]) {
    (
        DISPATCHES.load(Relaxed),
        LAST_KIND.load(Relaxed),
        SIZES.each_ref().map(|s| s.load(Relaxed)),
    )
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for FSR,
/// fixed for its life. A context is written whatever the runtime answered:
/// the title does not test the result (`gctx_ffx_fsr_create_context_q`).
pub extern "system" fn create_context(
    context: *mut *mut c_void,
    desc: *const u8,
    _alloc: *const c_void,
) -> u32 {
    let _zone = scl_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let (fsr, code) = crate::fsr::create(desc);
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        fsr,
    };
    tracing::info!(
        upscaler = "FSR",
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    drop(unsafe { Box::from_raw(ctx.cast::<Context>()) });
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(
            call,
            kind = format_args!("{kind:#x}"),
            "FSR: a FidelityFX description of a kind not answered (said once)"
        );
    }
}

/// `ffxQuery(context, description)`: the runtime's answer
/// ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { context.read() }
    };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(code) = crate::fsr::query(&ctx.fsr, desc) {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            // As FSR: 8 times the ratio of pixel areas.
            let count = (8.0f32 * (display as f32 / render as f32).powf(2.0)) as i32;
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
pub(crate) fn input_resource<'a>(
    list: &crate::host::HostList,
    resource: This,
) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = crate::resource::alias_of(resource)
        .is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
pub(crate) fn output_resource<'a>(
    list: &crate::host::HostList,
    resource: This,
) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

/// `ffxDispatch(context, description)`: the runtime's dispatch
/// ([`crate::fsr::dispatch`]).
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = scl_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let title_list = read::<usize>(desc, 0x10) as This;
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    LAST_KIND.store(FSR, Relaxed);
    DISPATCHES.fetch_add(1, Relaxed);
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            let jitter = [read::<f32>(desc, 0x168), read::<f32>(desc, 0x16C)];
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                upscaler = "FSR",
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    crate::fsr::dispatch(&ctx.fsr, ctx.flags, desc, title_list)
}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !crate::fsr::ready() {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let fsr = crate::fsr::report(frames);
    tracing::debug!(
        "  upscaler (SCL_UPSCALER) per frame: {fsr}; queries {:.2} phase counts, {:.2} jitters, {:.2} memory,          {:.2} other; last render {}x{}, output {}x{}",
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        SIZES[0].load(Relaxed),
        SIZES[1].load(Relaxed),
        SIZES[2].load(Relaxed),
        SIZES[3].load(Relaxed),
    );
}

/// (this tree's sampler bias asks for the render ratio of the upscaler; FSR
/// keeps no such figure here, so the bias stays at nothing.)
pub(crate) fn render_ratio() -> Option<f32> {
    None
}

#[cfg(test)]
mod tests {
    use super::{GRID, render_size_for};

    #[test]
    fn ultra_quality_renders_at_one_over_one_point_three_on_the_16_pixel_grid() {
        let scale = f64::from((1.0 / 1.3) as f32);
        assert_eq!(render_size_for(1920, 1080, scale), (1472, 832));
        assert_eq!(render_size_for(2560, 1440, scale), (1968, 1104));
        assert_eq!(render_size_for(3840, 2160, scale), (2960, 1664));
    }

    #[test]
    fn render_size_rounds_to_the_nearest_multiple_of_16_without_changing_other_presets() {
        for scale in [1.0, 1.0 / 1.3, 2.0 / 3.0, 0.58, 0.5, 1.0 / 3.0] {
            let (width, height) = render_size_for(3840, 2160, scale);
            assert_eq!(width % GRID, 0, "width for {scale}");
            assert_eq!(height % GRID, 0, "height for {scale}");
        }
        // The existing path never goes past the output's 16-pixel grid: 1080 -> 1072.
        assert_eq!(render_size_for(1920, 1080, 1.0), (1920, 1072));
        assert_eq!(render_size_for(1920, 1080, 2.0 / 3.0), (1280, 720));
        assert_eq!(render_size_for(1920, 1080, 0.58), (1120, 624));
        assert_eq!(render_size_for(1920, 1080, 0.5), (960, 544));
        assert_eq!(render_size_for(1920, 1080, 1.0 / 3.0), (640, 368));
        assert_eq!(render_size_for(1920, 1080, 0.75), (1440, 816));
    }
}
