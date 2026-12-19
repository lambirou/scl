//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

pub(crate) mod envshim;

/// Asserts a struct's size and field offsets against the Xbox console ABI.
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

pub mod firstperson;
mod host;
pub mod inputnames;
pub mod joinwake;
pub mod mapmouse;
pub mod modules;
pub mod mousehook;
pub mod natives;
pub mod population;
pub mod rainrange;
mod registry;
pub mod runtime;
pub mod settings;
pub mod vehicle;

pub use host::HostPolicy;
pub use modules::xmem::alias_pool_pages;
pub use registry::{HleExport, HleModule, registry};
pub use scl_gpu::antilag;
pub use scl_gpu::bvh;
pub use scl_gpu::cardmem;
pub use scl_gpu::cardzones;
pub use scl_gpu::console;
pub use scl_gpu::copyback;
pub use scl_gpu::descriptor::translate_as_host;
pub use scl_gpu::descriptor::view_slot_freed;
pub use scl_gpu::descriptor::view_slot_freeing;
pub use scl_gpu::dlss;
pub use scl_gpu::dlssfg;
pub use scl_gpu::fence::wait_for_change;
pub use scl_gpu::fence::wait_on_address;
pub use scl_gpu::ffx;
pub use scl_gpu::fsr;
pub use scl_gpu::heapfeed;
pub use scl_gpu::list::thin_drain;
pub use scl_gpu::mips;
pub use scl_gpu::nvprofile;
pub use scl_gpu::pager;
pub use scl_gpu::pieces;
pub use scl_gpu::reflex;
pub use scl_gpu::rootsize;
pub use scl_gpu::rr;
pub use scl_gpu::sharpen;
pub use scl_gpu::slotfree;
pub use scl_gpu::streamed;
pub use scl_gpu::sysreport;
pub use scl_gpu::tablefill;
#[cfg(feature = "diagnostics")]
pub use scl_gpu::tableslots;
pub use scl_gpu::texevents;
pub use scl_gpu::title_wc_heap;
pub use scl_gpu::wcdemand;
pub use scl_gpu::wcheap;
pub use scl_gpu::xefg;
pub use scl_gpu::xess;

use scl_loader::{ImportResolver, Provenance, Resolution};
use scl_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
