//! The lists of the compute queue (`LARP_ASYNC_COMPUTE`), on the card with
//! the debug layer: they are compute lists, of their own pools, and what the
//! layer records into them runs on the compute queue.

use std::sync::atomic::AtomicI32;

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;

use super::wait_test_support::{adapter_name, in_async_compute_child};
use super::*;
use crate::barriers::scope_hardware_test::Callback;
use crate::queues::{COMPUTE, GRAPHICS};

static ERROR: AtomicI32 = AtomicI32::new(-1);

fn listening() -> (&'static Host, Callback) {
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!("D3D12 adapter: {}", adapter_name(host));
    assert!(crate::queues::async_compute(), "the switch is on in this process");
    let callback = Callback::listen(host, &ERROR).expect("the D3D12 debug layer");
    (host, callback)
}

fn kind(list: &ID3D12GraphicsCommandList) -> D3D12_COMMAND_LIST_TYPE {
    // SAFETY: a plain query of a live list.
    unsafe { list.GetType() }
}

#[test]
#[ignore = "requires D3D12"]
fn lists_keep_their_queue_type_through_the_pools() {
    if !in_async_compute_child(concat!(module_path!(), "::lists_keep_their_queue_type_through_the_pools")) {
        return;
    }
    let (host, callback) = listening();
    let compute = host.new_list_of(true).expect("compute list");
    let direct = host.new_list().expect("direct list");
    assert_eq!(kind(&compute.list), D3D12_COMMAND_LIST_TYPE_COMPUTE);
    assert_eq!(kind(&direct.list), D3D12_COMMAND_LIST_TYPE_DIRECT);
    let closed = host.new_closed_list_of(true).expect("closed compute list");
    closed.reset();
    assert_eq!(kind(&closed.list), D3D12_COMMAND_LIST_TYPE_COMPUTE);

    // Small lists: kept and taken again by type.
    let a = host.small_list_of(true).expect("small compute list");
    let b = host.small_list_of(false).expect("small direct list");
    let (first_compute, first_direct) = (a.1.as_raw(), b.1.as_raw());
    for (small, list) in [(a, true), (b, false)] {
        // SAFETY: an open list of ours.
        unsafe { small.1.Close() }.expect("close");
        assert_eq!(is_compute_list(&small.1), list);
        keep_small(0, small, Vec::new());
    }
    let direct_again = host.small_list_of(false).expect("small direct list");
    let compute_again = host.small_list_of(true).expect("small compute list");
    assert_eq!(direct_again.1.as_raw(), first_direct);
    assert_eq!(compute_again.1.as_raw(), first_compute);

    let pair = host.own_pair_of(true).expect("compute pair");
    assert_eq!(kind(&pair.1), D3D12_COMMAND_LIST_TYPE_COMPUTE);

    // The guard: the first list of the wrong type is named.
    let sent = |list: &HostList| {
        list.close();
        Some(list.list.cast::<ID3D12CommandList>().expect("list"))
    };
    let lists = [sent(&compute), sent(&direct)];
    host.with_queue(COMPUTE, |q| {
        assert_eq!(mistyped(q, &lists), Some((1, D3D12_COMMAND_LIST_TYPE_DIRECT)));
    });
    host.with_queue(GRAPHICS, |q| {
        assert_eq!(mistyped(q, &lists), Some((0, D3D12_COMMAND_LIST_TYPE_COMPUTE)));
    });
    callback.assert_clean();
}

/// A compute shader writing `value + i` to word `i`, and its root signature:
/// `value` as a root constant, the words as a root UAV.
fn counting(device: &ID3D12Device) -> (ID3D12RootSignature, ID3D12PipelineState) {
    const SOURCE: &str = "RWByteAddressBuffer o : register(u0);
        cbuffer c : register(b0) { uint value; };
        [numthreads(64, 1, 1)] void main(uint3 i : SV_DispatchThreadID) { o.Store(i.x * 4, value + i.x); }";
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source lives through the call; the out pointer is ours.
    unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            windows::core::s!("counting"),
            None,
            None,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
            0,
            0,
            &mut code,
            None,
        )
    }
    .expect("compile");
    let code = code.expect("code");
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 1 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        ..Default::default()
    };
    let mut blob: Option<ID3DBlob> = None;
    // SAFETY: the description and its parameters live through the call, and
    // the blobs' bytes through the creations.
    unsafe {
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).expect("serialize");
        let blob = blob.expect("root signature");
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).expect("root signature");
        let pipeline = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.GetBufferPointer(),
                    BytecodeLength: code.GetBufferSize(),
                },
                ..Default::default()
            })
            .expect("pipeline");
        (root, pipeline)
    }
}

/// On one compute list: a fill ahead of it (its prelude), a dispatch, a
/// dispatch predication skips, a copy with the barriers of a card copy, the
/// title's wait, then the wait recorded anew (as for a list sent again), and
/// a list behind it. All of them run on the compute queue with no debug
/// layer error.
#[test]
#[ignore = "requires D3D12"]
fn the_layers_work_runs_on_the_compute_queue() {
    if !in_async_compute_child(concat!(module_path!(), "::the_layers_work_runs_on_the_compute_queue")) {
        return;
    }
    let (host, callback) = listening();
    let (root, pipeline) = counting(&host.device);
    let buffer = |size| host.uav_buffer(Pool::Copies, size).expect("buffer");
    let (words, skipped, chunk, predicate, behind_to) = (buffer(256), buffer(256), buffer(256), buffer(256), buffer(256));
    let (source, bytes) = host.upload_buffer(Pool::Copies, 256).expect("upload");
    // SAFETY: the upload buffer's own bytes.
    unsafe {
        bytes.write_bytes(0x5A, 256);
    }
    let back = host.read_back_buffer(Pool::ReadBack, 1024).expect("read back");

    let list = host.new_list_of(true).expect("compute list");
    list.mark_work();
    // The fill of the list's prelude: `source`'s bytes into `chunk`.
    list.card_fills.lock().unwrap().push((
        chunk.clone(),
        0,
        std::sync::Arc::new(crate::shadow::Shadow::pieces(source.clone(), 0, 256)),
        0,
        256,
    ));
    let address = |b: &ID3D12Resource| unsafe { b.GetGPUVirtualAddress() };
    // SAFETY: an open compute list, live objects and buffers.
    unsafe {
        list.list.SetComputeRootSignature(&root);
        list.list.SetPipelineState(&pipeline);
        list.list.SetComputeRoot32BitConstant(0, 100, 0);
        list.list.SetComputeRootUnorderedAccessView(1, address(&words));
        list.list.Dispatch(1, 1, 1);
        // `predicate` is zeros: the dispatch is skipped.
        list.list.SetPredication(&predicate, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
        list.list.SetComputeRootUnorderedAccessView(1, address(&skipped));
        list.list.Dispatch(1, 1, 1);
        list.list.SetPredication(None, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
    }
    crate::barriers::sync_wait(&list);
    let ordered = |sync, access, resource: &ID3D12Resource| {
        crate::barriers::Buffer::whole([sync, crate::barriers::SYNC_COPY], [access, crate::barriers::ACCESS_COPY_SOURCE], resource)
    };
    crate::barriers::record_buffers(
        &list,
        &[ordered(
            D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32,
            &words,
        )],
    );
    // SAFETY: an open list; live buffers and ranges inside them.
    unsafe {
        list.list.CopyBufferRegion(&back, 0, &words, 0, 256);
        list.list.CopyBufferRegion(&back, 256, &skipped, 0, 256);
        list.list.CopyBufferRegion(&back, 512, &chunk, 0, 256);
    }
    list.close();
    let (fence, t4) = host.submit_t4_cross_test(&[&list], COMPUTE, true);
    host.wait_for_fence_test(COMPUTE, fence, t4);
    callback.assert_clean();

    // The wait recorded anew, and a list behind: both compute lists, both
    // run on the compute queue.
    let again = host.sync_list(0, true).expect("the wait again");
    let behind = list
        .record_behind(|behind| {
            assert_eq!(kind(behind), D3D12_COMMAND_LIST_TYPE_COMPUTE);
            // SAFETY: an open list; live buffers.
            unsafe { behind.CopyBufferRegion(&behind_to, 0, &source, 0, 256) };
            // SAFETY: as above.
            unsafe { behind.CopyBufferRegion(&back, 768, &source, 0, 256) };
        })
        .expect("list behind");
    host.with_queue(COMPUTE, |q| {
        // SAFETY: closed lists of ours on their queue.
        unsafe { execute_lists(q, &[Some(again), Some(behind)]) };
    });
    let own: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("fence");
    host.with_queue(COMPUTE, |q| unsafe { q.Signal(&own, 1) }).expect("signal");
    // SAFETY: our fence; a null event waits in the call.
    unsafe { own.SetEventOnCompletion(1, HANDLE::default()) }.expect("wait");
    callback.assert_clean();

    let mut read = std::ptr::null_mut();
    // SAFETY: a read-back buffer of 1024 bytes the card is done with.
    let read = unsafe {
        back.Map(0, None, Some(&mut read)).expect("map");
        std::slice::from_raw_parts(read.cast::<u32>(), 256)
    };
    assert!(read[..64].iter().enumerate().all(|(i, &w)| w == 100 + i as u32), "dispatch");
    assert!(read[64..128].iter().all(|&w| w == 0), "predicated dispatch");
    assert!(read[128..192].iter().all(|&w| w == 0x5A5A_5A5A), "prelude fill");
    assert!(read[192..].iter().all(|&w| w == 0x5A5A_5A5A), "list behind");
}

/// The work a compute list cannot hold is left out of a title list of the
/// compute queue, and counted.
#[test]
#[ignore = "requires D3D12"]
fn a_compute_list_leaves_out_and_counts_what_it_cannot_hold() {
    if !in_async_compute_child(concat!(module_path!(), "::a_compute_list_leaves_out_and_counts_what_it_cannot_hold")) {
        return;
    }
    let (host, callback) = listening();
    let list = host.new_list_of(true).expect("compute list");
    let mut state = crate::draw::State::default();
    let before = crate::queues::refused_count(crate::queues::Refused::Draw);
    state.draw(&list, 3, 1, 0, 0);
    state.draw_indexed(&list, 3, 1, 0, 0, 0);
    assert_eq!(crate::queues::refused_count(crate::queues::Refused::Draw), before + 2);
    state.dispatch_mesh(&list, 1);
    assert_eq!(crate::queues::refused_count(crate::queues::Refused::Mesh), 1);
    // The title's direct calls for state of the graphics stages: the debug
    // layer would refuse any that reached the list.
    let states = crate::queues::refused_count(crate::queues::Refused::DrawState);
    crate::draw::viewports(&list, &[Default::default()]);
    crate::draw::scissors(&list, &[Default::default()]);
    crate::draw::blend_factor(&list, Some(&[1.0; 4]));
    crate::draw::stencil_ref(&list, 1);
    crate::draw::depth_bounds(&list, 0.0, 1.0);
    assert_eq!(crate::queues::refused_count(crate::queues::Refused::DrawState), states + 5);
    list.close();
    let (fence, t4) = host.submit_t4_cross_test(&[&list], COMPUTE, true);
    host.wait_for_fence_test(COMPUTE, fence, t4);
    callback.assert_clean();
}

#[cfg(feature = "diagnostics")]
#[test]
#[ignore = "requires D3D12"]
fn the_census_counts_a_direct_layout_texture_a_compute_list_reads() {
    if !in_async_compute_child(concat!(module_path!(), "::the_census_counts_a_direct_layout_texture_a_compute_list_reads"))
    {
        return;
    }
    use crate::compute_census::{N, count};
    let (host, _callback) = listening();
    let copy = crate::rrraw::guides::surfaces::test_owners_copy();
    let used_by_a_compute_list = |layout| {
        copy.stated(crate::barriers::WHOLE, layout);
        let before = count(N::UsedDirect);
        let list = host.new_list_of(true).expect("compute list");
        list.census.attach(2);
        list.uses(std::ptr::null_mut(), &copy, 0x40);
        list.close();
        // Census at submission; the list is not run, as its read of a
        // DIRECT_QUEUE layout is the error counted.
        list.census_submitted();
        count(N::UsedDirect) - before
    };
    assert_eq!(used_by_a_compute_list(crate::barriers::LAYOUT_COMMON), 0);
    assert_eq!(used_by_a_compute_list(19), 1);
}
