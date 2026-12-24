//! Title barriers on compute lists (`LARP_ASYNC_COMPUTE`), on the card with
//! the debug layer: what is published is what was recorded, a discarded
//! texture of the alias pool reads zero, and each queue sees what the other
//! wrote.

use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_SAMPLE_DESC,
};

use super::scope_hardware_test::{
    Callback, POOL_AT, POOL_PART, TitleTexture, parts_share, place_pool, title_barrier,
};
use super::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE,
    ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE, LAYOUT_RENDER_TARGET,
    LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, SYNC_ALL, SYNC_ALL_SHADING,
    SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_NONE, SYNC_RENDER_TARGET,
};
use super::{
    ACCESS_CONSTANT_BUFFER, ACCESS_DEPTH_STENCIL_READ, ACCESS_INDIRECT_ARGUMENT, ACCESS_RTAS_READ,
    ACCESS_RTAS_WRITE, ACCESS_VERTEX_BUFFER, ComputeScratch, Global, LAYOUT_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL,
    SYNC_SPLIT, emit_globals_and_textures,
};
use crate::queues::{Refused, refused_count};
use crate::host::wait_test_support::{adapter_name, in_async_compute_child};
use crate::host::{Host, HostList, host};
use crate::queues::{COMPUTE, GRAPHICS};

const NOTHING: (u32, u32, u32) = (SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
const ANY: (u32, u32, u32) = (SYNC_ALL, 0, LAYOUT_COMMON);
const TARGET: (u32, u32, u32) = (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET, LAYOUT_RENDER_TARGET);
const UNORDERED: (u32, u32, u32) = (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS);
const READ: (u32, u32, u32) = (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE);
const COPY_TO: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_DEST, LAYOUT_COPY_DEST);
const COPY_FROM: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_SOURCE, LAYOUT_COPY_SOURCE);
const DISCARD: u32 = 1;

static ERROR: AtomicI32 = AtomicI32::new(-1);

fn listening() -> (&'static Host, Callback) {
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!("D3D12 adapter: {}", adapter_name(host));
    assert!(crate::queues::async_compute(), "the switch is on in this process");
    let callback = Callback::listen(host, &ERROR).expect("the D3D12 debug layer");
    (host, callback)
}

/// Sends `list` to its queue and waits for that queue.
fn run(host: &Host, list: &HostList) {
    list.close();
    let queue = if list.compute { COMPUTE } else { GRAPHICS };
    let (fence, t4) = host.submit_t4_cross_test(&[list], queue, true);
    host.wait_for_fence_test(queue, fence, t4);
}

/// The first `len` bytes of a read-back buffer the card is done with.
fn bytes_of(buffer: &ID3D12Resource, len: usize) -> Vec<u8> {
    let mut at = std::ptr::null_mut();
    // SAFETY: a read-back buffer of at least `len` bytes, written by lists
    // that have run.
    unsafe {
        buffer.Map(0, None, Some(&mut at)).expect("map");
        let bytes = std::slice::from_raw_parts(at.cast::<u8>(), len).to_vec();
        buffer.Unmap(0, None);
        bytes
    }
}

fn compute_list(host: &Host) -> HostList {
    let list = host.new_list_of(true).expect("compute list");
    list.mark_work();
    list
}

#[test]
#[ignore = "requires D3D12"]
fn what_a_compute_list_publishes_is_what_it_records() {
    if !in_async_compute_child(concat!(module_path!(), "::what_a_compute_list_publishes_is_what_it_records")) {
        return;
    }
    let (host, callback) = listening();
    // (the layout the title names after, the one published)
    for (named, published) in [
        (0, 0),
        (1, 1),
        (3, 3),
        (6, 1),
        (7, 7),
        (8, 8),
        (18, 0),
        (19, 1),
        (20, 3),
        (21, 1),
        (22, 7),
        (23, 8),
        (2, 0),
    ] {
        let texture = TitleTexture::new(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            1,
            D3D12_RESOURCE_STATE_COMMON,
        );
        let access = match named {
            3 | 20 => ACCESS_UNORDERED_ACCESS,
            6 | 21 => ACCESS_SHADER_RESOURCE,
            7 | 22 => ACCESS_COPY_SOURCE,
            8 | 23 => ACCESS_COPY_DEST,
            2 => ACCESS_RENDER_TARGET,
            _ => 0,
        };
        let list = compute_list(host);
        title_barrier(&list, texture.entry(ANY, (SYNC_ALL, access, named), 0));
        super::flush(&list);
        assert_eq!(list.layout_of_now(&texture.1, 0), Some(published), "layout {named}");
        run(host, &list);
        // The next list states the published layout as the one the texture
        // is in: the debug layer refuses any other.
        let next = compute_list(host);
        title_barrier(&next, texture.entry((SYNC_ALL, 0, published), ANY, 0));
        run(host, &next);
        callback.assert_clean();
    }
}

#[test]
#[ignore = "requires D3D12"]
fn a_discarded_pool_texture_reads_zero_on_a_compute_list() {
    if !in_async_compute_child(concat!(module_path!(), "::a_discarded_pool_texture_reads_zero_on_a_compute_list")) {
        return;
    }
    let (host, callback) = listening();
    const HALF: usize = 64 << 20;
    let room = std::alloc::Layout::from_size_align(2 * HALF, 64 << 10).unwrap();
    // SAFETY: a nonzero size; never given back, as the title's memory
    // outlives its resources.
    let base = unsafe { std::alloc::alloc_zeroed(room) } as usize;
    assert_ne!(base, 0);
    POOL_AT.store(base, Relaxed);
    POOL_PART.store(HALF, Relaxed);
    crate::regions::mapped_pages_from(parts_share);

    let (rt, ua) = (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let shaped = |format, flags| D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 2048,
        Height: 1024,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let filler = D3D12_RESOURCE_DESC1 { Height: 3072, ..shaped(DXGI_FORMAT_R16G16B16A16_FLOAT, rt | ua) };
    for (what, desc, to) in [
        ("RGBA16F target", shaped(DXGI_FORMAT_R16G16B16A16_FLOAT, rt), READ),
        ("R11G11B10F target", shaped(DXGI_FORMAT_R11G11B10_FLOAT, rt), READ),
        ("RGBA8 target", shaped(DXGI_FORMAT_R8G8B8A8_UNORM, rt), READ),
        ("RGBA16F target, unordered", shaped(DXGI_FORMAT_R16G16B16A16_FLOAT, rt | ua), UNORDERED),
        ("RGBA16 typeless, unordered", shaped(DXGI_FORMAT_R16G16B16A16_TYPELESS, ua), UNORDERED),
    ] {
        place_pool(base, 2);
        let [first, second] = TitleTexture::in_pool([(base, &filler), (base + HALF, &desc)]);
        assert!(first.1.pooled() && second.1.pooled(), "{what}: placed in the pool's heap");

        // The other member's texels, on the graphics queue.
        let drawn = host.new_list().expect("list");
        drawn.mark_work();
        title_barrier(&drawn, first.entry(NOTHING, TARGET, DISCARD));
        super::flush(&drawn);
        let rtv = host.rtv(0, Some(&first.1.texture), None);
        // SAFETY: an open list, a view of a live texture in the target layout.
        unsafe { drawn.list.ClearRenderTargetView(rtv, &[0.75; 4], None) };
        title_barrier(&drawn, first.entry(TARGET, NOTHING, 0));
        run(host, &drawn);

        let list = compute_list(host);
        title_barrier(&list, second.entry(NOTHING, to, DISCARD));
        title_barrier(&list, second.entry(to, COPY_FROM, 0));
        super::flush(&list);
        let (buffer, placed) = crate::capture::read_back(&host.device, &list.list, &second.1.texture).unwrap();
        let shape = placed.Footprint;
        let rows = shape.Height as usize;
        let wide = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS].contains(&desc.Format);
        let row = shape.Width as usize * if wide { 8 } else { 4 };
        assert_eq!(shape.RowPitch as usize, row);
        run(host, &list);
        callback.assert_clean();
        let texels = bytes_of(&buffer, row * rows);
        let stale = texels.iter().filter(|&&b| b != 0).count();
        eprintln!("{what}: {stale} of {} bytes not zero", texels.len());
        assert_eq!(stale, 0, "{what}");
    }
}

/// Each round: the compute queue copies the round's value into a texture and
/// the graphics queue copies it out; then the graphics queue clears a render
/// target to a value of the round and the compute queue copies that out. Each
/// reader is told to wait on the writer's fence with the layer's own wait.
#[test]
#[ignore = "requires D3D12"]
fn each_queue_reads_what_the_other_wrote() {
    if !in_async_compute_child(concat!(module_path!(), "::each_queue_reads_what_the_other_wrote")) {
        return;
    }
    let (host, callback) = listening();
    const ROUNDS: usize = 1000;
    // 64 x 4 texels of 8 bytes: 512 a row.
    const ROW: usize = 512;
    let new_texture = || {
        TitleTexture::new(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            1,
            D3D12_RESOURCE_STATE_COMMON,
        )
    };
    let (copied, cleared) = (new_texture(), new_texture());
    let new_buffer = || {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: ROW as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a valid description of a buffer.
        unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        }
        .expect("buffer");
        buffer.expect("buffer")
    };
    // One written by each queue and read by the other.
    let (compute_made, graphics_made) = (new_buffer(), new_buffer());
    let mut buffers_out: Vec<(usize, ID3D12Resource, ID3D12Resource)> = Vec::new();
    // A list's copy of `bytes` of `value` into `to`.
    let write_buffer = |list: &HostList, to: &ID3D12Resource, value: u8| {
        let (source, bytes) = list.upload(host, ROW as u64).unwrap();
        // SAFETY: the upload's own bytes; an open list and live buffers.
        unsafe {
            bytes.write_bytes(value, ROW);
            list.list.CopyBufferRegion(to, 0, &source, 0, ROW as u64);
        }
    };
    // A list's copy of `from` into a read-back buffer.
    let read_buffer = |list: &HostList, from: &ID3D12Resource| {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        // SAFETY: a plain query of a live resource.
        let desc = unsafe { from.GetDesc() };
        let mut to: Option<ID3D12Resource> = None;
        // SAFETY: a buffer's description; an open list and live buffers.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut to,
                )
                .expect("read-back buffer");
            let to = to.expect("read-back buffer");
            list.list.CopyBufferRegion(&to, 0, from, 0, ROW as u64);
            to
        }
    };
    let mut kept = Vec::new();
    // What each round's readers copied out, checked once they have run.
    let mut read_out: Vec<(usize, ID3D12Resource, ID3D12Resource)> = Vec::new();
    let out = |list: &HostList, texture: &TitleTexture| {
        let (buffer, placed) = crate::capture::read_back(&host.device, &list.list, &texture.1.texture).unwrap();
        assert_eq!(placed.Footprint.RowPitch as usize, ROW);
        buffer
    };
    let send = |list: &HostList| {
        list.close();
        let queue = if list.compute { COMPUTE } else { GRAPHICS };
        host.submit_t4_cross_test(&[list], queue, true).0
    };
    for round in 0..ROUNDS {
        // Compute writes.
        let write = compute_list(host);
        title_barrier(&write, copied.entry(ANY, COPY_TO, 0));
        super::flush(&write);
        let (source, bytes) = write.upload(host, (ROW * 4) as u64).unwrap();
        // SAFETY: the upload's own bytes.
        unsafe { bytes.write_bytes((round % 251) as u8, ROW * 4) };
        let at = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(&source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                        Width: 64,
                        Height: 4,
                        Depth: 1,
                        RowPitch: ROW as u32,
                    },
                },
            },
        };
        // SAFETY: an open list, live resources borrowed by the locations.
        unsafe { write.list.CopyTextureRegion(&at(&copied.1.texture), 0, 0, 0, &from, None) };
        title_barrier(&write, copied.entry(COPY_TO, ANY, 0));
        write_buffer(&write, &compute_made, (round % 241) as u8);
        let written = send(&write);
        // Graphics reads it.
        let read = host.new_list().expect("list");
        read.mark_work();
        title_barrier(&read, copied.entry(ANY, COPY_FROM, 0));
        super::flush(&read);
        let from_compute = out(&read, &copied);
        title_barrier(&read, copied.entry(COPY_FROM, ANY, 0));
        let buffer_from_compute = read_buffer(&read, &compute_made);
        host.order_test(GRAPHICS, written);
        send(&read);

        // Graphics writes a target.
        let clear = host.new_list().expect("list");
        clear.mark_work();
        title_barrier(&clear, cleared.entry(ANY, TARGET, 0));
        super::flush(&clear);
        let rtv = host.rtv(0, Some(&cleared.1.texture), None);
        // SAFETY: an open list, a view of a live texture in the target layout.
        unsafe { clear.list.ClearRenderTargetView(rtv, &[(round % 7) as f32; 4], None) };
        title_barrier(&clear, cleared.entry(TARGET, ANY, 0));
        write_buffer(&clear, &graphics_made, (round % 239) as u8);
        let drawn = send(&clear);
        // Compute reads it.
        let read_back = compute_list(host);
        title_barrier(&read_back, cleared.entry(ANY, COPY_FROM, 0));
        super::flush(&read_back);
        let from_graphics = out(&read_back, &cleared);
        title_barrier(&read_back, cleared.entry(COPY_FROM, ANY, 0));
        let buffer_from_graphics = read_buffer(&read_back, &graphics_made);
        buffers_out.push((round, buffer_from_compute, buffer_from_graphics));
        host.order_test(COMPUTE, drawn);
        let done = send(&read_back);
        kept.extend([write, read, clear, read_back]);
        read_out.push((round, from_compute, from_graphics));
        // Bounded: the lists of a few rounds in the air at a time.
        if round % 32 == 31 || round + 1 == ROUNDS {
            host.wait_for_fence_test(COMPUTE, done, 0);
            kept.clear();
            callback.assert_clean();
            for (round, from_compute, from_graphics) in buffers_out.drain(..) {
                assert!(
                    bytes_of(&from_compute, ROW).iter().all(|&b| b == (round % 241) as u8),
                    "buffer, compute to graphics, round {round}"
                );
                assert!(
                    bytes_of(&from_graphics, ROW).iter().all(|&b| b == (round % 239) as u8),
                    "buffer, graphics to compute, round {round}"
                );
            }
            for (round, from_compute, from_graphics) in read_out.drain(..) {
                assert!(
                    bytes_of(&from_compute, ROW * 4).iter().all(|&b| b == (round % 251) as u8),
                    "compute to graphics, round {round}"
                );
                // (The half float of the round's value.)
                let value = [0x0000u16, 0x3C00, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600][round % 7];
                assert!(
                    bytes_of(&from_graphics, ROW * 4)
                        .chunks_exact(2)
                        .all(|c| u16::from_le_bytes([c[0], c[1]]) == value),
                    "graphics to compute, round {round}"
                );
            }
        }
    }
    callback.assert_clean();
}

/// Records `globals` alone on a compute list of its own, as they are, and
/// closes it: whether D3D12 takes them (the close and the debug layer).
fn taken(host: &Host, globals: &[Global]) -> bool {
    // SAFETY: a fresh allocator and list on the device; both are leaked, as
    // a list that does not close is of no further use.
    let (allocator, list): (ID3D12CommandAllocator, ID3D12GraphicsCommandList7) = unsafe {
        let allocator: ID3D12CommandAllocator =
            host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("allocator");
        let list = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None);
        (allocator, list.expect("list"))
    };
    ERROR.store(-1, Relaxed);
    emit_globals_and_textures(&list, globals, &[]);
    // SAFETY: an open list.
    let closed = unsafe { list.cast::<ID3D12GraphicsCommandList>().expect("list").Close() };
    std::mem::forget((allocator, list));
    closed.is_ok() && ERROR.load(Relaxed) == -1
}

#[test]
#[ignore = "requires D3D12"]
fn every_filtered_global_closes_on_a_compute_list() {
    if !in_async_compute_child(concat!(module_path!(), "::every_filtered_global_closes_on_a_compute_list")) {
        return;
    }
    let (host, callback) = listening();
    let named = [
        0,
        ACCESS_NO_ACCESS,
        ACCESS_CONSTANT_BUFFER,
        ACCESS_UNORDERED_ACCESS,
        ACCESS_SHADER_RESOURCE,
        ACCESS_INDIRECT_ARGUMENT,
        ACCESS_COPY_DEST,
        ACCESS_COPY_SOURCE,
        ACCESS_RTAS_READ,
        ACCESS_RTAS_WRITE,
    ];
    // As they are: what the runtime takes of the accesses a compute list
    // names. It refuses any access after COMMON before but COMMON, and
    // nothing else of these.
    for before in named {
        for after in named {
            let g = Global { sync: [SYNC_ALL, SYNC_ALL], access: [before, after] };
            assert_eq!(taken(host, &[g]), before != 0 || after == 0, "{before:#x} -> {after:#x}");
        }
    }
    // Filtered: every pair, the graphics accesses with them.
    let all: Vec<u32> = named.into_iter().chain([ACCESS_VERTEX_BUFFER, ACCESS_RENDER_TARGET, 0x1000]).collect();
    let mut scratch = ComputeScratch::default();
    for &before in &all {
        for &after in &all {
            for sync in [SYNC_ALL, SYNC_SPLIT] {
                scratch.filter(&[Global { sync: [sync, sync], access: [before, after] }], &[], &[]);
                assert!(
                    scratch.globals.is_empty() || taken(host, &scratch.globals),
                    "{before:#x} -> {after:#x} as {:?}",
                    scratch.globals
                );
            }
        }
    }
    callback.assert_clean();
}

#[test]
#[ignore = "requires D3D12"]
fn a_refused_layout_leaves_a_list_that_closes() {
    if !in_async_compute_child(concat!(module_path!(), "::a_refused_layout_leaves_a_list_that_closes")) {
        return;
    }
    let (host, callback) = listening();
    let texture = TitleTexture::new(
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        1,
        D3D12_RESOURCE_STATE_COMMON,
    );
    let drawn = host.new_list().expect("list");
    drawn.mark_work();
    title_barrier(&drawn, texture.entry(ANY, TARGET, 0));
    run(host, &drawn);

    let before = refused_count(Refused::GraphicsBefore);
    let list = compute_list(host);
    // The title's, out of the target layout.
    title_barrier(&list, texture.entry(TARGET, READ, 0));
    super::flush(&list);
    // The layer's two around a copy, of which neither can be stated.
    let layout = list.layout_of_now(&texture.1, 0).expect("layout");
    assert_eq!(layout, LAYOUT_RENDER_TARGET, "nothing published");
    let [there, back] = super::around(&texture.1.texture, super::WHOLE, layout, ACCESS_COPY_SOURCE);
    super::record_textures(&list.list, &[there]);
    super::record_textures(&list.list, &[back]);
    run(host, &list);
    assert_eq!(refused_count(Refused::GraphicsBefore) - before, 3);

    // A layout a compute list can name, taken into one of the graphics
    // stages' with an access it cannot: the common layout, any access.
    let next = compute_list(host);
    let other = TitleTexture::new(
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        1,
        D3D12_RESOURCE_STATE_COMMON,
    );
    title_barrier(&next, other.entry(ANY, UNORDERED, 0));
    let graphics_only = (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ, LAYOUT_DEPTH_STENCIL_READ);
    title_barrier(&next, other.entry(UNORDERED, graphics_only, 0));
    title_barrier(&next, other.entry(graphics_only, READ, 0));
    run(host, &next);
    callback.assert_clean();

    // UNDEFINED to UNDEFINED, an access barrier alone, with accesses of the
    // graphics stages on either side or both.
    let target = (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET, LAYOUT_UNDEFINED);
    let depth = (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ, LAYOUT_UNDEFINED);
    let read = (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE, LAYOUT_UNDEFINED);
    for (what, from, to) in
        [("graphics before", target, read), ("graphics after", read, depth), ("both graphics", target, depth)]
    {
        let list = compute_list(host);
        title_barrier(&list, texture.entry(from, to, 0));
        run(host, &list);
        assert_eq!(ERROR.load(Relaxed), -1, "{what}");
    }
    callback.assert_clean();
}
