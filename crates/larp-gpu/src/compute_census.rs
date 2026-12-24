//! Diagnostics (`LARP_CARD_TIMES`): what the title's compute queue lists
//! (kind 2) record that a `D3D12_COMMAND_LIST_TYPE_COMPUTE` list could not
//! hold. Counts only, logged once per report window.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::host::HostList;

/// The counters, and their names in the report line.
macro_rules! counters {
    ($($n:ident = $name:literal,)*) => {
        #[derive(Clone, Copy)]
        pub(crate) enum N { $($n,)* }
        const NAMES: &[&str] = &[$($name,)*];
    };
}

counters! {
    Submissions = "submissions",
    Lists = "lists",
    Dispatches = "dispatches",
    BarrierCalls = "title_barrier_calls",
    TitleTextures = "title_texture_barriers",
    LayerTextures = "layer_texture_barriers",
    Draws = "draws",
    DrawStates = "draw_state_calls",
    Meshes = "mesh_dispatches",
    TargetClears = "target_clears",
    Resolves = "resolves",
    Queries = "occlusion_queries",
    PlanePasses = "depth_plane_passes",
    DiscardClears = "discard_target_clears",
    Upscales = "upscaler_dispatches",
    Reconstructions = "rr_dispatches",
    RawDispatches = "rr_raw_dispatches",
    HitSnapshots = "rr_hit_snapshots",
    FrameGenInputs = "frame_gen_captures",
    Sharpens = "sharpens",
    QueryCloses = "query_closes",
    TitleBeforeGraphics = "title_before_graphics",
    TitleBeforeDirect = "title_before_direct",
    TitleAfterGraphics = "title_after_graphics",
    TitleAfterDirect = "title_after_direct",
    LayerBeforeGraphics = "layer_before_graphics",
    LayerBeforeDirect = "layer_before_direct",
    LayerAfterGraphics = "layer_after_graphics",
    LayerAfterDirect = "layer_after_direct",
    DroppedReads = "title_dropped_reads_not_compute",
    StateGenericRead = "state_layout_direct_generic_read",
    NamedGenericRead = "named_direct_generic_read",
    FoundGraphics = "found_before_graphics",
    FoundDirect = "found_before_direct",
    FoundGenericRead = "found_direct_generic_read",
    DiscardsUnheld = "found_discards_not_held",
    UsedDirect = "used_published_direct",
    OwnUse = "legacy_own_use",
    Prelude = "legacy_prelude_generic_read",
}

static COUNT: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
static SAID: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
/// The first hits of a counter that are logged one by one.
const SAY: u64 = 8;

/// What a host list carries for the census.
#[derive(Default)]
pub(crate) struct List {
    compute: AtomicBool,
    /// Textures the list's first barrier takes out of UNDEFINED: their
    /// published layout is not one a barrier of the list states.
    discarded: [AtomicUsize; 32],
}

impl List {
    /// The host list now records a title list of kind `kind`.
    pub(crate) fn attach(&self, kind: u32) {
        self.compute.store(kind == 2 && crate::cardzones::times(), Relaxed);
        for slot in &self.discarded {
            slot.store(0, Relaxed);
        }
    }

    pub(crate) fn clear(&self) {
        self.compute.store(false, Relaxed);
    }

    pub(crate) fn compute(&self) -> bool {
        self.compute.load(Relaxed)
    }

    pub(crate) fn discarded(&self, texture: usize) {
        let free = self.discarded.iter().any(|slot| {
            slot.compare_exchange(0, texture, Relaxed, Relaxed).map_or_else(|held| held == texture, |_| true)
        });
        if !free {
            COUNT[N::DiscardsUnheld as usize].fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn was_discarded(&self, texture: usize) -> bool {
        self.discarded.iter().any(|slot| slot.load(Relaxed) == texture)
    }
}

/// Adds `by` to `n` if `list` records a title compute list.
pub(crate) fn add(list: &HostList, n: N, by: u64) {
    if list.census.compute() {
        COUNT[n as usize].fetch_add(by, Relaxed);
    }
}

/// [`add`] of one, with the first [`SAY`] logged with `what`.
pub(crate) fn hit(list: &HostList, n: N, what: impl FnOnce() -> String) {
    if !list.census.compute() {
        return;
    }
    let at = n as usize;
    COUNT[at].fetch_add(1, Relaxed);
    if SAID[at].load(Relaxed) < SAY && SAID[at].fetch_add(1, Relaxed) < SAY {
        tracing::info!("first hits on compute lists: {}: {}", NAMES[at], what());
    }
}

/// A host texture's format and size, for a hit's line.
pub(crate) fn texture(copy: &crate::resource::HostTexture) -> String {
    let desc = copy.desc();
    format!("format {} {}x{}", desc.Format.0, desc.Width, desc.Height)
}

/// The host texture's object name, where objects are named
/// (`crate::host::names_on`): empty otherwise.
pub(crate) fn name(copy: &crate::resource::HostTexture) -> String {
    use windows::Win32::Graphics::Direct3D::WKPDID_D3DDebugObjectNameW;
    let mut name = [0u16; 512];
    let mut size = std::mem::size_of_val(&name) as u32;
    // SAFETY: a live resource, and a buffer of `size` bytes.
    let got = unsafe {
        copy.texture.GetPrivateData(&WKPDID_D3DDebugObjectNameW, &mut size, Some(name.as_mut_ptr().cast()))
    };
    let units = if got.is_ok() { size as usize / 2 } else { 0 };
    String::from_utf16_lossy(&name[..units]).trim_end_matches('\0').to_string()
}

/// Where a barrier layout may stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layout {
    /// A compute list takes it (UNDEFINED too).
    Compute,
    /// The graphics stages' (targets, depth, resolve, shading rate) and video.
    Graphics,
    /// `DIRECT_QUEUE_*`.
    Direct,
}

pub(crate) const DIRECT_GENERIC_READ: u32 = 19;

pub(crate) fn layout(layout: u32) -> Layout {
    match layout {
        2 | 4 | 5 | 9..=17 => Layout::Graphics,
        18..=23 => Layout::Direct,
        _ => Layout::Compute,
    }
}

/// Whether a compute list takes legacy state `state`.
pub(crate) fn state_legal(state: u32) -> bool {
    // VERTEX_AND_CONSTANT_BUFFER, UNORDERED_ACCESS, NON_PIXEL_SHADER_RESOURCE,
    // INDIRECT_ARGUMENT, COPY_DEST, COPY_SOURCE, RAYTRACING_ACCELERATION_STRUCTURE.
    const COMPUTE: u32 = 0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;
    state & !COMPUTE == 0
}

/// The two sides of one texture barrier, the title's own or the layer's.
pub(crate) fn barrier(list: &HostList, title: bool, sides: [u32; 2], what: impl Fn() -> String) {
    if !list.census.compute() {
        return;
    }
    add(list, if title { N::TitleTextures } else { N::LayerTextures }, 1);
    let counters = match title {
        true => [[N::TitleBeforeGraphics, N::TitleBeforeDirect], [N::TitleAfterGraphics, N::TitleAfterDirect]],
        false => [[N::LayerBeforeGraphics, N::LayerBeforeDirect], [N::LayerAfterGraphics, N::LayerAfterDirect]],
    };
    for (side, [graphics, direct]) in sides.into_iter().zip(counters) {
        let n = match layout(side) {
            Layout::Compute => continue,
            Layout::Graphics => graphics,
            Layout::Direct => direct,
        };
        hit(list, n, || format!("layout {side}, {}", what()));
        if side == DIRECT_GENERIC_READ {
            add(list, N::NamedGenericRead, 1);
        }
    }
}

/// Barriers of the layer's own on the textures of a title compute list.
pub(crate) fn layer(list: &HostList, barriers: &[crate::barriers::Texture], place: &str) {
    for t in barriers {
        barrier(list, false, t.layout, || format!("{place}, texture {:p}", t.resource()));
    }
}

/// How often `n` was counted in the window so far.
#[cfg(test)]
pub(crate) fn count(n: N) -> u64 {
    COUNT[n as usize].load(Relaxed)
}

/// The report window's line.
pub(crate) fn report() {
    use std::fmt::Write;
    if !crate::cardzones::times() {
        return;
    }
    let counts: [u64; NAMES.len()] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mut line = String::from("compute census:");
    for (name, n) in NAMES.iter().zip(counts) {
        let _ = write!(line, " {name}={n}");
    }
    // After sides a compute list would get as the plain layout.
    let replaced = counts[N::TitleAfterDirect as usize] + counts[N::LayerAfterDirect as usize];
    let _ = write!(line, " after_sides_to_replace={replaced}");
    tracing::info!("{line}");
}

#[cfg(test)]
mod tests {
    use super::{Layout, layout, state_legal};

    #[test]
    fn layouts_are_sorted_by_the_queue_that_takes_them() {
        for l in [0, 1, 3, 6, 7, 8, 24, 25, 26, 27, 28, 29, u32::MAX] {
            assert_eq!(layout(l), Layout::Compute, "{l}");
        }
        for l in [2, 4, 5, 9, 10, 11] {
            assert_eq!(layout(l), Layout::Graphics, "{l}");
        }
        for l in 18..=23 {
            assert_eq!(layout(l), Layout::Direct, "{l}");
        }
    }

    #[test]
    fn graphics_states_are_illegal_on_compute() {
        for state in [0, 0x1, 0x8, 0x40, 0x200, 0x400, 0x800, 0x40_0000, 0x840] {
            assert!(state_legal(state), "{state:#x}");
        }
        // Index, target, depth, pixel reads, resolve and GENERIC_READ.
        for state in [0x2, 0x4, 0x10, 0x20, 0x80, 0x100, 0x1000, 0x2000, 0xac3] {
            assert!(!state_legal(state), "{state:#x}");
        }
    }
}
