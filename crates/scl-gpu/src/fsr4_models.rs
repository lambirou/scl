//! Which FSR 4 network AMD's upscaler DLL runs (`SCL_FSR4_MODEL`).
//!
//! The upscaler DLL registers one provider per network, all under the one
//! version: FP8 for RDNA 4, INT8 for RDNA 3, INT8 for RDNA 2 (`Navi2`) and
//! Lite (INT8) for the RDNA 3.5 and Van Gogh APUs. Creating a context runs
//! each provider's support check in that order and takes the first that
//! answers yes; the checks read the device's FP8 extensions and the AMD
//! family and revision `gdi32`'s `D3DKMTQueryAdapterInfo` reports. The
//! providers are found by their MSVC RTTI class names and SCL's check goes in
//! each one's vtable slot: Auto asks AMD's check, a chosen network answers yes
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

/// The support check's slot in each provider's vtable.
const CHECK_SLOT: usize = 2;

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

/// A section of the mapped image, by RVA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Section {
    rva: usize,
    size: usize,
}

fn u16_at(image: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    Some(u16::from_le_bytes(image.get(at..end)?.try_into().ok()?))
}

fn u32_at(image: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(image.get(at..end)?.try_into().ok()?))
}

fn u64_at(image: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    Some(u64::from_le_bytes(image.get(at..end)?.try_into().ok()?))
}

/// The named section of a mapped PE image's headers.
fn section(image: &[u8], name: &[u8]) -> Option<Section> {
    let nt = usize::try_from(u32_at(image, 0x3c)?).ok()?;
    let count = usize::from(u16_at(image, nt.checked_add(6)?)?);
    let optional = usize::from(u16_at(image, nt.checked_add(20)?)?);
    let table = nt.checked_add(24)?.checked_add(optional)?;
    (0..count).find_map(|i| {
        let at = table.checked_add(i.checked_mul(40)?)?;
        let raw = image.get(at..at.checked_add(8)?)?;
        let len = raw.iter().position(|&b| b == 0).unwrap_or(8);
        (&raw[..len] == name).then(|| Section {
            size: u32_at(image, at + 8).unwrap_or(0) as usize,
            rva: u32_at(image, at + 12).unwrap_or(0) as usize,
        })
    })
}

/// The PE32+ mapped image size from its optional header, after checking the
/// DOS and PE signatures so an unexpected mapping fails without reading past
/// its headers.
fn image_size(headers: &[u8]) -> Result<usize, String> {
    let nt = usize::try_from(u32_at(headers, 0x3c).ok_or("no DOS header")?)
        .map_err(|_| String::from("no PE header"))?;
    if u32_at(headers, nt) != Some(0x0000_4550) {
        return Err(String::from("no PE header"));
    }
    let optional = nt.checked_add(24).ok_or("no PE optional header")?;
    if u16_at(headers, optional) != Some(0x20b) {
        return Err(String::from("not a PE32+ image"));
    }
    let size = u32_at(headers, optional.checked_add(56).ok_or("no image size")?)
        .ok_or("no image size")? as usize;
    if size == 0 {
        return Err(String::from("empty PE image"));
    }
    Ok(size)
}

/// The RVA of the support check's slot in the vtable of the class named
/// `class` (MSVC x64 RTTI): its type descriptor's name, the complete object
/// locator (signature 1, offset 0, its own RVA last) naming that descriptor
/// in `.rdata`, and the vtable after the locator's address there.
fn check_slot(image: &[u8], base: u64, rdata: Section, class: &[u8]) -> Option<usize> {
    let rdata_end = rdata.rva.checked_add(rdata.size)?.min(image.len());
    let names = image
        .windows(class.len())
        .enumerate()
        .filter(|(_, w)| *w == class)
        .map(|(at, _)| at);
    names
        .filter_map(|name| u32::try_from(name.checked_sub(0x10)?).ok())
        .find_map(|descriptor| {
            let locator = (rdata.rva..=rdata_end.checked_sub(0x18)?)
                .step_by(4)
                .find(|&at| {
                    u32_at(image, at) == Some(1)
                        && u32_at(image, at + 4) == Some(0)
                        && u32_at(image, at + 0xc) == Some(descriptor)
                        && u32_at(image, at + 0x14) == u32::try_from(at).ok()
                })?;
            let pointer = base.checked_add(locator as u64)?;
            let meta = (rdata.rva..=rdata_end.checked_sub(8)?)
                .step_by(8)
                .find(|&at| u64_at(image, at) == Some(pointer))?;
            let slot = meta.checked_add(8)?.checked_add(CHECK_SLOT * 8)?;
            (slot.checked_add(8)? <= rdata_end).then_some(slot)
        })
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

/// Loads the upscaler DLL from `SCL_FSR_PATH` if AMD's loader has not loaded
/// it yet, then finds it by name and pins it so the patched vtables stay
/// mapped.
fn upscaler(folder: &str) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW, GetModuleHandleW,
        LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    const DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";
    let name = wide(DLL);
    // SAFETY: a terminated module name; the lookup takes no reference.
    let mut module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        let path = format!("{}\\{}", folder.trim_end_matches(['\\', '/']), DLL);
        let w = wide(&path);
        // SAFETY: a terminated full path. The altered search finds the
        // upscaler's dependencies from that folder.
        let loaded = unsafe {
            LoadLibraryExW(
                w.as_ptr(),
                std::ptr::null_mut(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        if loaded.is_null() {
            return Err(format!("could not load {path}"));
        }
        // Keep our LoadLibrary reference (never FreeLibrary) and pin the
        // module against any later unload of the patched vtables.
        let mut pinned = std::ptr::null_mut();
        // SAFETY: a terminated name of the module just loaded.
        if unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN, name.as_ptr(), &mut pinned) }
            == 0
        {
            tracing::warn!(path = %path, "FSR: could not pin the upscaler DLL; keeping our LoadLibrary reference");
        }
        // SAFETY: a terminated name of the module just loaded.
        let found = unsafe { GetModuleHandleW(name.as_ptr()) };
        module = if found.is_null() { loaded } else { found };
    } else {
        // AMD's loader already mapped it; pin the same module so the patched
        // vtables outlive any later FreeLibrary.
        let mut pinned = std::ptr::null_mut();
        // SAFETY: a terminated module name.
        if unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN, name.as_ptr(), &mut pinned) }
            == 0
        {
            tracing::warn!("FSR: could not pin the upscaler DLL; AMD's loader keeps it loaded");
        }
    }
    Ok(module as usize)
}

/// Replaces one 8-byte vtable slot, restoring its page protection and flushing
/// the instruction cache.
fn replace_slot(at: usize, value: usize, rollback: usize) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let size = std::mem::size_of::<usize>();
    let mut old = 0u32;
    // SAFETY: the slot is in the loaded DLL's read-only data, and no context
    // exists yet to call a provider's support check concurrently.
    if unsafe { VirtualProtect(at as *const _, size, PAGE_READWRITE, &mut old) } == 0 {
        let error = unsafe { GetLastError() };
        return Err(format!("VirtualProtect failed (error {error})"));
    }
    // SAFETY: the page is writable for this store; no check runs concurrently.
    unsafe { (at as *mut usize).write_unaligned(value) };
    // SAFETY: restore the slot page's original protection.
    let restored = unsafe { VirtualProtect(at as *const _, size, old, &mut old) };
    // SAFETY: flush stale instruction state for the modified pointer.
    unsafe { FlushInstructionCache(GetCurrentProcess(), at as *const _, size) };
    if restored == 0 {
        let error = unsafe { GetLastError() };
        // A failed protection restore must not strand our detour. Reopen the
        // page, put the original pointer back, and try to restore protection.
        let mut retry_old = 0u32;
        if unsafe { VirtualProtect(at as *const _, size, PAGE_READWRITE, &mut retry_old) } != 0 {
            unsafe { (at as *mut usize).write_unaligned(rollback) };
            let mut ignored = 0u32;
            let _ = unsafe { VirtualProtect(at as *const _, size, old, &mut ignored) };
        }
        return Err(format!("VirtualProtect restore failed (error {error})"));
    }
    Ok(())
}

/// Puts SCL's checks in the upscaler DLL mapped at `base`, after its `DllMain`
/// made the providers. A DLL without the providers (another version) keeps
/// AMD's choice and returns why.
///
/// # Safety
/// `base` is the upscaler DLL's mapped image, whose code runs on no other
/// thread yet.
unsafe fn hook(base: usize) -> Result<(), String> {
    if base == 0 {
        return Err(String::from("the upscaler DLL is not mapped"));
    }
    // SAFETY: the headers of the mapped image.
    let headers = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    let size = image_size(headers)?;
    // SAFETY: the whole mapped image is readable.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    let rdata = section(image, b".rdata").ok_or("no .rdata section in the upscaler DLL")?;
    let text = section(image, b".text").ok_or("no .text section in the upscaler DLL")?;
    let text_start = base
        .checked_add(text.rva)
        .ok_or("the .text start overflows")?;
    let text_end = text_start
        .checked_add(text.size)
        .ok_or("the .text end overflows")?;
    let mut slots = [0usize; 4];
    let mut addresses = [0usize; 4];
    let mut originals = [0usize; 4];
    for (i, (model, class)) in PROVIDERS.iter().enumerate() {
        slots[i] = check_slot(image, base as u64, rdata, class).ok_or_else(|| {
            format!(
                "no {} provider in the upscaler DLL (unknown version)",
                model.short()
            )
        })?;
        let original = u64_at(image, slots[i]).unwrap_or(0) as usize;
        if !(text_start..text_end).contains(&original) {
            return Err(format!(
                "the {} provider's check is not in .text: {original:#x}",
                model.short()
            ));
        }
        if slots[..i].contains(&slots[i]) {
            return Err(format!(
                "the {} provider's vtable slot is shared with another provider",
                model.short()
            ));
        }
        addresses[i] = base
            .checked_add(slots[i])
            .ok_or("a vtable slot address overflows")?;
        originals[i] = original;
    }
    let mut patched = 0usize;
    for (i, &at) in addresses.iter().enumerate() {
        ORIGINAL[i].store(originals[i], Ordering::SeqCst);
        if let Err(why) = replace_slot(at, CHECKS[i] as usize, originals[i]) {
            // Undo the slots already replaced so no provider is left half
            // hooked and every check keeps AMD's choice.
            for j in 0..patched {
                let _ = replace_slot(addresses[j], originals[j], CHECKS[j] as usize);
            }
            for original in &ORIGINAL {
                original.store(0, Ordering::SeqCst);
            }
            return Err(format!(
                "the {} provider's check could not be replaced: {why}",
                PROVIDERS[i].0.short()
            ));
        }
        patched += 1;
    }
    HOOKED.store(true, Ordering::SeqCst);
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
            CHOSEN.store(model as u8, Ordering::SeqCst);
            if model == Fsr4Model::Auto {
                return Ok(());
            }
            upscaler(folder).and_then(|base| {
                // SAFETY: the DLL was just loaded, or AMD's loader loaded it,
                // and no upscaler context exists yet to call its checks.
                unsafe { hook(base) }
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

    /// A mapped image laid out like MSVC's x64 output: headers, `.rdata`
    /// holding a locator and a vtable, `.data` holding the type descriptor.
    fn image(class: &[u8]) -> (Vec<u8>, u64, usize) {
        let base = 0x1_8000_0000u64;
        let mut image = vec![0u8; 0x4000];
        let nt = 0x80;
        image[0x3c..0x40].copy_from_slice(&(nt as u32).to_le_bytes());
        image[nt..nt + 4].copy_from_slice(&0x0000_4550u32.to_le_bytes());
        image[nt + 6..nt + 8].copy_from_slice(&2u16.to_le_bytes());
        image[nt + 20..nt + 22].copy_from_slice(&0xf0u16.to_le_bytes());
        let optional = nt + 24;
        image[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        let image_len = image.len() as u32;
        image[optional + 56..optional + 60].copy_from_slice(&image_len.to_le_bytes());
        let table = optional + 0xf0;
        for (i, (name, rva)) in [(&b".rdata"[..], 0x1000u32), (b".data", 0x3000)]
            .into_iter()
            .enumerate()
        {
            let at = table + i * 40;
            image[at..at + name.len()].copy_from_slice(name);
            image[at + 8..at + 12].copy_from_slice(&0x1000u32.to_le_bytes());
            image[at + 12..at + 16].copy_from_slice(&rva.to_le_bytes());
        }
        // The name once more earlier in the image, with no locator naming it:
        // the search goes on past it.
        image[0x1800..0x1800 + class.len()].copy_from_slice(class);
        let descriptor = 0x3100usize;
        image[descriptor + 0x10..descriptor + 0x10 + class.len()].copy_from_slice(class);
        let locator = 0x1200usize;
        image[locator..locator + 4].copy_from_slice(&1u32.to_le_bytes());
        image[locator + 0xc..locator + 0x10].copy_from_slice(&(descriptor as u32).to_le_bytes());
        image[locator + 0x14..locator + 0x18].copy_from_slice(&(locator as u32).to_le_bytes());
        let meta = 0x1400usize;
        image[meta..meta + 8].copy_from_slice(&(base + locator as u64).to_le_bytes());
        (image, base, meta + 8 + CHECK_SLOT * 8)
    }

    #[test]
    fn the_check_slot_is_found_through_the_class_rtti() {
        let class = PROVIDERS[1].1;
        let (image, base, slot) = image(class);
        assert_eq!(
            image_size(&image),
            Ok(0x4000),
            "the synthetic image is PE32+"
        );
        let rdata = section(&image, b".rdata").expect(".rdata");
        assert_eq!(
            rdata,
            Section {
                rva: 0x1000,
                size: 0x1000
            }
        );
        assert_eq!(check_slot(&image, base, rdata, class), Some(slot));
        assert_eq!(
            check_slot(&image, base, rdata, PROVIDERS[3].1),
            None,
            "a class the DLL does not hold"
        );
    }
}
