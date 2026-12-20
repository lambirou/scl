//! Static-sampler helpers for pipeline blob names.
//!
//! NVIDIA's sampler-order workaround is gone with NVIDIA support: what
//! remains is the anisotropy floor tag that gives raised samplers another
//! root signature (and so another blob name).

use scl_shader::emit::StaticSampler;

/// What the name of a blob takes when `SCL_ANISOTROPY` changes one of its
/// pipeline's samplers: such a pipeline has another root signature, so its
/// saved blob is another file, and the blobs saved without the switch stay
/// good for a start without it. Empty when nothing changes.
pub(crate) fn places(samplers: &[StaticSampler]) -> Vec<u8> {
    raised_tag(samplers, crate::sampler::anisotropy_floor())
}

/// The anisotropic filters (`D3D12_FILTER_ANISOTROPIC` 0x55 and its
/// comparison, minimum and maximum forms).
fn anisotropic(filter: u32) -> bool {
    filter & 0x7f == 0x55
}

/// The level a static sampler filters at on the host (`SCL_ANISOTROPY`
/// raises the anisotropic ones).
pub(crate) fn host_anisotropy(filter: u32, level: u32) -> u32 {
    crate::sampler::raised(
        level,
        anisotropic(filter),
        crate::sampler::anisotropy_floor(),
    )
}

fn raised_tag(samplers: &[StaticSampler], floor: Option<u32>) -> Vec<u8> {
    let changed = samplers.iter().any(|s| {
        crate::sampler::raised(s.max_anisotropy, anisotropic(s.filter), floor) != s.max_anisotropy
    });
    match floor {
        Some(n) if changed => [b"anisotropy at least".as_slice(), &n.to_le_bytes()].concat(),
        _ => Vec::new(),
    }
}
