//! Which FSR 4 network AMD's upscaler DLL runs (`SCL_FSR4_MODEL`).
//!
//! The upscaler DLL registers one provider per network, all under the one
//! version: FP8 for RDNA 4, INT8 for RDNA 3, INT8 for RDNA 2 (`Navi2`) and
//! Lite (INT8) for the RDNA 3.5 and Van Gogh APUs. Creating a context runs
//! each provider's support check in that order and takes the first that
//! answers yes; the checks read the device's FP8 extensions and the AMD
//! family and revision `gdi32`'s `D3DKMTQueryAdapterInfo` reports. The
//! verified build has four known provider slots. SCL installs its checks in
//! these slots only for explicit selection. A chosen network answers yes
//! only for itself (FP8 still needs AMD's FP8 support check).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

/// `SCL_FSR4_MODEL`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Fsr4Model {
    /// AMD's own choice for the card.
    #[default]
    Auto,
    Fp8,
    Int8,
    /// The INT8 network as built for RDNA 2.
    Int8Rdna2,
    Lite,
}

impl Fsr4Model {
    /// The name the log gives the network.
    pub(crate) fn short(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fp8 => "fp8",
            Self::Int8 => "int8",
            Self::Int8Rdna2 => "int8_rdna2",
            Self::Lite => "lite",
        }
    }

    /// Reads one `SCL_FSR4_MODEL` value, accepting any case and hyphens or
    /// spaces as separators (`INT8-RDNA2`, `int8 rdna2`).
    fn parse(value: &str) -> Option<Self> {
        let key: String = value
            .trim()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match key.as_str() {
            "auto" => Some(Self::Auto),
            "fp8" => Some(Self::Fp8),
            "int8" => Some(Self::Int8),
            "int8rdna2" => Some(Self::Int8Rdna2),
            "lite" => Some(Self::Lite),
            _ => None,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Fp8,
            2 => Self::Int8,
            3 => Self::Int8Rdna2,
            4 => Self::Lite,
            _ => Self::Auto,
        }
    }
}

/// The providers' classes, in the order the DLL tries them.
const PROVIDERS: [(Fsr4Model, &[u8]); 4] = [
    (Fsr4Model::Fp8, b".?AVffxProvider_FSR4@@\0"),
    (Fsr4Model::Int8, b".?AVffxProvider_FSR4_Int8@@\0"),
    (Fsr4Model::Int8Rdna2, b".?AVffxProvider_FSR4_Int8_Navi2@@\0"),
    (Fsr4Model::Lite, b".?AVffxProvider_FSR4Lite_Int8@@\0"),
];

static CHOSEN: AtomicU8 = AtomicU8::new(Fsr4Model::Auto as u8);
static ORIGINAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static HOOKED: AtomicBool = AtomicBool::new(false);

fn hooked() -> bool {
    HOOKED.load(Ordering::SeqCst)
}

/// The network `SCL_FSR4_MODEL` chose (Auto before [`prepare`]).
pub(crate) fn chosen() -> Fsr4Model {
    Fsr4Model::from_u8(CHOSEN.load(Ordering::SeqCst))
}

type Check = unsafe extern "win64" fn(this: usize, desc: usize) -> u8;

/// Whether the provider of `own` answers yes, given what was chosen and AMD's
/// own answer.
fn answer(chosen: Fsr4Model, own: Fsr4Model, amd: impl FnOnce() -> bool) -> bool {
    match chosen {
        Fsr4Model::Auto => amd(),
        // FP8 needs the device's FP8 matrices: AMD's check says whether it has
        // them.
        Fsr4Model::Fp8 => own == Fsr4Model::Fp8 && amd(),
        chosen => own == chosen,
    }
}

fn check(index: usize, this: usize, desc: usize) -> u8 {
    let own = PROVIDERS[index].0;
    let original = ORIGINAL[index].load(Ordering::SeqCst);
    // SAFETY: `original` is the DLL's own check, read from this slot before it
    // was replaced.
    let amd = || {
        original != 0 && unsafe { std::mem::transmute::<usize, Check>(original)(this, desc) } != 0
    };
    // Without a device the DLL only lists versions, and a DLL hooked only in
    // part keeps its own choice.
    if desc == 0 || !hooked() {
        return u8::from(amd());
    }
    u8::from(answer(chosen(), own, amd))
}

unsafe extern "win64" fn check_fp8(this: usize, desc: usize) -> u8 {
    check(0, this, desc)
}

unsafe extern "win64" fn check_int8(this: usize, desc: usize) -> u8 {
    check(1, this, desc)
}

unsafe extern "win64" fn check_int8_rdna2(this: usize, desc: usize) -> u8 {
    check(2, this, desc)
}

unsafe extern "win64" fn check_lite(this: usize, desc: usize) -> u8 {
    check(3, this, desc)
}

const CHECKS: [Check; 4] = [check_fp8, check_int8, check_int8_rdna2, check_lite];

// AMD 4.1.2.4555 x64. Slot 2 of each MSVC provider vtable, in PROVIDERS
// order (PengVIn bd66bed). The file digest, slot RVAs and target RVAs form
// one ABI profile. Never infer the calling convention from RTTI alone.
const DIGEST: &str = "e4e6c7b867b8f8767ebf710fd97187d21432542458ca55e816b7b2803fe97834";
const SLOTS: [usize; 4] = [0x36353b0, 0x3635270, 0x3635300, 0x36351d8];
const TARGETS: [usize; 4] = [0xada0, 0x9960, 0xa3c0, 0x7cd0];
const PAGE: usize = 0x3635000;
const PAGE_SIZE: usize = 4096;

fn known_file(file: impl std::io::Read) -> Result<(), String> {
    let mut hash = blake3::Hasher::new();
    hash.update_reader(file).map_err(|e| e.to_string())?;
    if hash.finalize().to_hex().as_str() != DIGEST {
        return Err("unrecognized upscaler binary, expected the verified 4.1.2.4555 build".into());
    }
    Ok(())
}

fn install(model: Fsr4Model, load: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if model == Fsr4Model::Auto {
        return Ok(());
    }
    load()
}

// The four slots share one read-only page. A failed protection change
// leaves it writable, so undo every store before retrying protection.
fn transaction(
    mut write: impl FnMut(bool),
    mut restore: impl FnMut() -> bool,
) -> Result<(), String> {
    write(true);
    if restore() {
        return Ok(());
    }
    write(false);
    if !restore() {
        return Err("provider pointers restored, failed to restore page protection twice".into());
    }
    Err("provider changes rolled back after protection failure".into())
}

fn verify_slots(
    base: usize,
    mut read: impl FnMut(usize) -> Option<usize>,
) -> Result<[usize; 4], String> {
    let expected = TARGETS.map(|rva| base + rva);
    for (i, slot) in SLOTS.iter().enumerate() {
        if read(base + slot) != Some(expected[i]) {
            return Err(format!(
                "unexpected or inaccessible {} provider slot",
                PROVIDERS[i].0.short()
            ));
        }
    }
    Ok(expected)
}

fn upscaler(folder: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::System::{
        Diagnostics::Debug::ReadProcessMemory,
        LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleW, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
        },
        Memory::{
            MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_READONLY,
            PAGE_READWRITE, VirtualProtect, VirtualQuery,
        },
        Threading::GetCurrentProcess,
    };
    const DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";
    let path = std::path::Path::new(folder)
        .join(DLL)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    // Deny writes and replacement until the loader has mapped this file.
    let file = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .map_err(|e| e.to_string())?;
    known_file(&file)?;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let name: Vec<_> = DLL.encode_utf16().chain([0]).collect();
    // SAFETY: both names are NUL terminated. Retain the LoadLibrary
    // reference for the process lifetime, including on rollback.
    let existing = unsafe { GetModuleHandleW(name.as_ptr()) };
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
    };
    if module.is_null() || (!existing.is_null() && existing != module) {
        return Err("missing or conflicting upscaler module".into());
    }
    let mut actual = vec![0u16; 32768];
    // SAFETY: the output buffer holds the specified number of wide chars.
    let n =
        unsafe { GetModuleFileNameW(module, actual.as_mut_ptr(), actual.len() as u32) } as usize;
    use std::os::windows::ffi::OsStringExt;
    if n == 0
        || n >= actual.len()
        || std::path::PathBuf::from(std::ffi::OsString::from_wide(&actual[..n]))
            .canonicalize()
            .map_err(|e| e.to_string())?
            != path
    {
        return Err("upscaler module path mismatch".into());
    }
    let base = module as usize;
    let page = (base + PAGE) as *const std::ffi::c_void;
    let valid = |addr: usize, protection: u32| {
        // SAFETY: VirtualQuery fills an output structure without dereferencing addr here.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info);
        unsafe {
            VirtualQuery(addr as *const _, &mut info, size) == size
                && info.AllocationBase == module
                && info.State == MEM_COMMIT
                && info.Type == MEM_IMAGE
                && info.Protect == protection
        }
    };
    if !valid(page as usize, PAGE_READONLY)
        || !TARGETS.iter().all(|r| valid(base + r, PAGE_EXECUTE_READ))
    {
        return Err("unexpected provider page ownership or protection".into());
    }
    let originals = verify_slots(base, |addr| {
        let mut value = 0usize;
        let mut copied = 0;
        // SAFETY: the OS checks accessibility and copies one pointer into a local value.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                addr as *const _,
                (&mut value as *mut usize).cast(),
                8,
                &mut copied,
            )
        };
        (ok != 0 && copied == 8).then_some(value)
    })?;
    for (saved, original) in ORIGINAL.iter().zip(originals) {
        saved.store(original, Ordering::SeqCst)
    }
    let mut old = 0;
    // SAFETY: validated single image page, before the first AMD query.
    if unsafe { VirtualProtect(page, PAGE_SIZE, PAGE_READWRITE, &mut old) } == 0 {
        return Err("cannot make provider page writable".into());
    }
    transaction(
        |enable| {
            for (i, slot) in SLOTS.iter().enumerate() {
                // SAFETY: aligned slots in the writable page. Calls during a
                // partial install forward to the retained original pointers.
                unsafe { AtomicUsize::from_ptr((base + slot) as *mut usize) }.store(
                    if enable {
                        CHECKS[i] as usize
                    } else {
                        originals[i]
                    },
                    Ordering::SeqCst,
                );
            }
        },
        || {
            let mut ignored = 0;
            // SAFETY: same page, original protection saved above.
            unsafe { VirtualProtect(page, PAGE_SIZE, old, &mut ignored) != 0 }
        },
    )?;
    Ok(())
}
/// Applies an explicit `SCL_FSR4_MODEL` selection. Auto is deliberately
/// passive: it does not load, inspect, or hook an upscaler DLL.
pub(crate) fn prepare(folder: &str) -> Result<(), String> {
    static ANSWER: OnceLock<Result<(), String>> = OnceLock::new();
    ANSWER
        .get_or_init(|| {
            let model = match crate::envshim::var("SCL_FSR4_MODEL") {
                Ok(raw) => Fsr4Model::parse(&raw).unwrap_or_else(|| {
                    tracing::warn!(
                        value = raw.trim(),
                        "FSR: unknown SCL_FSR4_MODEL value, using auto"
                    );
                    Fsr4Model::Auto
                }),
                Err(_) => Fsr4Model::Auto,
            };
            install(model, || {
                upscaler(folder)?;
                CHOSEN.store(model as u8, Ordering::SeqCst);
                HOOKED.store(true, Ordering::SeqCst);
                Ok(())
            })
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_network_is_the_only_provider_that_answers_yes() {
        use Fsr4Model::*;
        // (chosen, AMD's answer for each provider in order, the providers
        // answering yes)
        let cases: &[(Fsr4Model, [bool; 4], [bool; 4])] = &[
            (
                Auto,
                [true, false, false, false],
                [true, false, false, false],
            ),
            (
                Auto,
                [false, true, false, false],
                [false, true, false, false],
            ),
            (
                Auto,
                [false, false, false, true],
                [false, false, false, true],
            ),
            (Auto, [true, true, true, true], [true, true, true, true]),
            (
                Fp8,
                [true, false, false, false],
                [true, false, false, false],
            ),
            (
                Fp8,
                [false, true, false, false],
                [false, false, false, false],
            ),
            (
                Int8,
                [true, false, false, false],
                [false, true, false, false],
            ),
            (
                Int8Rdna2,
                [true, true, false, false],
                [false, false, true, false],
            ),
            (
                Lite,
                [true, false, false, false],
                [false, false, false, true],
            ),
        ];
        for &(chosen, amd_answers, want) in cases {
            let got: Vec<bool> = PROVIDERS
                .iter()
                .zip(amd_answers)
                .map(|((own, _), amd)| answer(chosen, *own, || amd))
                .collect();
            assert_eq!(got, want, "{chosen:?} with AMD answering {amd_answers:?}");
        }
        // A network chosen outright runs without AMD's check for the card:
        // that is the point of choosing it. FP8 still asks for FP8 support.
        for chosen in [Int8, Int8Rdna2, Lite] {
            for (own, _) in PROVIDERS {
                answer(chosen, own, || {
                    panic!("AMD's check asked for {own:?} with {chosen:?} chosen")
                });
            }
        }
        for (own, _) in PROVIDERS {
            if own != Fp8 {
                answer(Fp8, own, || {
                    panic!("AMD's check asked for {own:?} with Fp8 chosen")
                });
            }
        }
    }

    #[test]
    fn model_names_accept_case_and_separators() {
        use Fsr4Model::*;
        assert_eq!(Fsr4Model::parse("auto"), Some(Auto));
        assert_eq!(Fsr4Model::parse(" FP8 "), Some(Fp8));
        assert_eq!(Fsr4Model::parse("Int8"), Some(Int8));
        assert_eq!(Fsr4Model::parse("int8_rdna2"), Some(Int8Rdna2));
        assert_eq!(Fsr4Model::parse("LITE"), Some(Lite));
        for spelled in ["INT8-RDNA2", "int8 rdna2", " Int8_Rdna2 ", "int8 - rdna 2"] {
            assert_eq!(
                Fsr4Model::parse(spelled),
                Some(Int8Rdna2),
                "{spelled:?} names INT8 RDNA 2"
            );
        }
        assert_eq!(Fsr4Model::parse("fp9"), None);
        assert_eq!(Fsr4Model::parse(""), None);
    }

    #[test]
    fn auto_never_loads_and_unknown_files_are_rejected() {
        assert!(install(Fsr4Model::Auto, || panic!("no load")).is_ok());
        assert!(install(Fsr4Model::Int8, || known_file(&b"unknown"[..])).is_err());
    }

    #[test]
    fn slots_share_a_page_and_unknown_or_unreadable_targets_are_rejected() {
        let base = 0x180000000;
        for slot in SLOTS {
            assert_eq!(slot % 8, 0);
            assert!((PAGE..PAGE + PAGE_SIZE).contains(&slot));
        }
        let read = |addr: usize| {
            SLOTS
                .iter()
                .position(|&r| base + r == addr)
                .map(|i| base + TARGETS[i])
        };
        assert_eq!(verify_slots(base, read).unwrap(), TARGETS.map(|x| base + x));
        for slot in SLOTS {
            for bad in [None, Some(base + 1)] {
                assert!(
                    verify_slots(base, |addr| if addr == base + slot {
                        bad
                    } else {
                        read(addr)
                    })
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn failed_restore_reverts_all_four_slots_before_retry() {
        use std::cell::Cell;
        for retry in [true, false] {
            let active = Cell::new(false);
            let mut calls = 0;
            let err = transaction(
                |enable| active.set(enable),
                || {
                    calls += 1;
                    assert_eq!(active.get(), calls == 1);
                    calls == 2 && retry
                },
            )
            .unwrap_err();
            assert!(!active.get());
            assert_eq!(calls, 2);
            assert_eq!(err.contains("twice"), !retry);
        }
        let mut active = false;
        transaction(|enable| active = enable, || true).unwrap();
        assert!(active);
    }
}
