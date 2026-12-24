use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use super::*;

pub(crate) struct QueueGate(ID3D12Fence, Sender<()>);

impl QueueGate {
    pub(crate) fn new(host: &Host, queue: usize, timeout: Duration) -> Self {
        let fence: ID3D12Fence =
            unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        unsafe { host.queues[queue].Wait(&fence, 1) }.unwrap();
        let (cancel, stopped) = channel();
        let watchdog_fence = fence.clone();
        // Keep a synchronous submission from hanging the suite if it
        // incorrectly waits for this queue before the test can resume it.
        std::thread::spawn(move || {
            if stopped.recv_timeout(timeout).is_err() {
                let _ = unsafe { watchdog_fence.Signal(1) };
            }
        });
        Self(fence, cancel)
    }

    pub(crate) fn is_closed(&self) -> bool {
        unsafe { self.0.GetCompletedValue() == 0 }
    }
}

impl Drop for QueueGate {
    fn drop(&mut self) {
        let result = unsafe { self.0.Signal(1) };
        let _ = self.1.send(());
        if !std::thread::panicking() {
            result.expect("release the host queue gate");
        }
    }
}

#[derive(Debug)]
pub(crate) struct QueueState {
    pub signalled: u64,
    pub completed: u64,
    pub waited_for_other: u64,
}

pub(crate) fn queue_state(host: &Host, queue: usize) -> QueueState {
    QueueState {
        signalled: host.signalled[queue].load(Ordering::Acquire),
        completed: unsafe { host.fences[queue].GetCompletedValue() },
        waited_for_other: host.waited.lock().unwrap_or_else(|e| e.into_inner())[queue],
    }
}

/// A private line for testing the same lookup without a device or relay.
pub(crate) fn signal_marks(
    fence: crate::object::This,
    mark: u64,
    submitted: u64,
    earlier: Option<(crate::queue::Written, bool)>,
) -> Option<[u64; 2]> {
    let mut line = Line::default();
    if let Some((what, landing)) = earlier {
        line.line.push(Late::Write(8, what, 8, 0, None));
        if landing {
            line.take_for_landing(1);
        }
    }
    line.line.push(Late::Signal(
        crate::fence::FenceRef::retain(fence),
        5,
        [0, mark],
    ));
    fence_marks(&mut line, fence, 5, [0, submitted], &mut None)
}

/// One submitted flight with a separate group mark for its stores.
pub(crate) fn write_marks(
    fence: crate::object::This,
    writes: &[(usize, crate::queue::Written, usize)],
) -> Option<[u64; 2]> {
    let mut line = Line::default();
    line.line.push(test_flight(1, 12));
    for &(at, what, bytes) in writes {
        line.line.push(Late::Write(at, what, bytes, 9, None));
    }
    fence_marks(&mut line, fence, 5, [0, 12], &mut None)
}

fn test_flight(queue: usize, fence: u64) -> Late {
    Late::Run(Box::new(Flight {
        number: 1,
        queue,
        fence,
        t4_fence: 0,
        lists: Vec::new(),
        order: Vec::new(),
        card: None,
        back: Vec::new(),
        closed: Vec::new(),
        backs: Vec::new(),
        touch: None,
        layers: Vec::new(),
        sent_at: Default::default(),
    }))
}

/// The second flight cannot precede a mark on the first queue, but the
/// consumer might inherit a dependency on the second queue as well.
pub(crate) fn signal_after_foreign_store(
    fence: crate::object::This,
    landing: bool,
    store_address: usize,
    marks: [u64; 2],
) -> (Option<[u64; 2]>, Option<FenceFallback>) {
    let mut line = Line::default();
    line.line.push(test_flight(1, 9));
    line.line.push(test_flight(0, 7));
    line.line.push(Late::Write(store_address, crate::queue::Written::Value(3), 8, 7, None));
    if landing {
        line.take_for_landing(3);
    }
    line.line.push(Late::Signal(crate::fence::FenceRef::retain(fence), 5, marks));
    let mut fallback = None;
    let ready = fence_marks(&mut line, fence, 5, [7, 9], &mut fallback);
    (ready, fallback)
}

/// The compute queue's switch is read once a process, so its hardware tests
/// run in a process of their own, with the debug layer and GPU-based
/// validation. In the test's own process: runs the test `name` (its full
/// path, as `module_path!` gives it) there, and false. In that process:
/// true.
pub(crate) fn in_async_compute_child(name: &str) -> bool {
    const CHILD: &str = "LARP_TEST_ASYNC_COMPUTE_CHILD";
    // libtest names omit the crate prefix.
    let name = name.split_once("::").expect("fully qualified test name").1;
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("test executable"));
    if cfg!(feature = "diagnostics") {
        // The compute census counts only with the card's times.
        child.env("LARP_CARD_TIMES", "1");
    }
    let output = child
        .args(["--exact", name, "--include-ignored", "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .env("LARP_ASYNC_COMPUTE", "1")
        .env("LARP_D3D12_DEBUG", "1")
        .env("LARP_D3D12_GBV", "1")
        .env("LARP_ALIAS_SHARE", "1")
        .output()
        .expect("run the compute queue test's process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("{stdout}\n{stderr}");
    assert!(output.status.success() && stdout.contains("1 passed"), "{name}: {}", output.status);
    false
}

pub(crate) fn adapter_name(host: &Host) -> String {
    let adapter = host
        .adapter
        .as_ref()
        .expect("identify the test's D3D12 adapter");
    let description = unsafe { adapter.GetDesc1() }.expect("describe the test's D3D12 adapter");
    String::from_utf16_lossy(&description.Description)
        .trim_end_matches('\0')
        .to_owned()
}
