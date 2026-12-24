use callback::wake::{Wake, WakeHandle};
use callback_graph::{CallbackSchedule, PoolIndex, ThreadPoolConfig, ThreadPoolConfigList};
use crossbeam::channel::{self, Receiver, Sender};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

const IDLE: usize = 0;
const QUEUED: usize = 1;
const RUNNING: usize = 2;
const RETRIGGERED: usize = 3;
const WAITING: usize = 4;
const READINESS_CHANGED: usize = 5;
const STATE_MASK: usize = (1 << callback::wake::SCHEDULER_STATE_BITS) - 1;
const READY_SHIFT: u32 = callback::wake::SCHEDULER_STATE_BITS;

pub(crate) struct PoolState {
    pub config: ThreadPoolConfig,
    work_tx: Sender<usize>,
    pub work_rx: Receiver<usize>,
}

struct NodeState {
    /// Low bits hold scheduler state; high bits hold required-input readiness.
    state: AtomicUsize,
    required_mask: usize,
    pool: PoolIndex,
    deadline: AtomicI64,
}

impl NodeState {
    fn ready(&self, state: usize) -> bool {
        state & self.required_mask == self.required_mask
    }
}

fn readiness_mask(count: usize) -> usize {
    assert!(count <= callback::MAX_REQUIRED_INPUTS);
    if count == 0 {
        0
    } else {
        ((1usize << count) - 1) << READY_SHIFT
    }
}

/// Scheduling metadata only: this may outlive a run, but owns no borrowed nodes.
pub(crate) struct Scheduler {
    active: AtomicUsize,
    completed: AtomicUsize,
    timers_enabled: Mutex<bool>,
    /// Wakes the shared readiness waitset for poll requests and shutdown.
    pub(crate) external_stop: std::sync::OnceLock<WakeHandle>,
    pub(crate) poll_requested: AtomicUsize,
    pub(crate) poll_completed: AtomicUsize,
    /// Extra shutdown wakeups registered by foreign input sources.
    stop_wakers: Mutex<Vec<WakeHandle>>,
    pub pools: Vec<PoolState>,
    nodes: Vec<NodeState>,
    stopped: AtomicBool,
    stop_tx: Mutex<Option<Sender<()>>>,
    pub stop_rx: Receiver<()>,
    timer_tx: Sender<()>,
    pub timer_rx: Receiver<()>,
}

impl Scheduler {
    pub fn new(
        schedules: &[CallbackSchedule],
        configs: &ThreadPoolConfigList,
        required_inputs: &[usize],
    ) -> Arc<Self> {
        assert_eq!(schedules.len(), required_inputs.len());
        let pools = configs
            .iter_indexed()
            .map(|(pool, config)| {
                let capacity = schedules.iter().filter(|s| s.pool == pool).count().max(1);
                let (work_tx, work_rx) = channel::bounded(capacity);
                PoolState {
                    config: config.clone(),
                    work_tx,
                    work_rx,
                }
            })
            .collect();
        // Capacity zero makes crossbeam allocate a packet every time a receiver
        // registers with a select. Only sender disconnection matters here.
        let (stop_tx, stop_rx) = channel::bounded(1);
        let (timer_tx, timer_rx) = channel::bounded(1);
        Arc::new(Self {
            active: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            timers_enabled: Mutex::new(true),
            external_stop: std::sync::OnceLock::new(),
            poll_requested: AtomicUsize::new(0),
            poll_completed: AtomicUsize::new(0),
            stop_wakers: Mutex::new(Vec::new()),
            pools,
            nodes: schedules
                .iter()
                .zip(required_inputs)
                .map(|(s, &required)| NodeState {
                    state: AtomicUsize::new(IDLE),
                    required_mask: readiness_mask(required),
                    pool: s.pool,
                    deadline: AtomicI64::new(
                        callback::time::FrameworkTime::INVALID.to_nanoseconds(),
                    ),
                })
                .collect(),
            stopped: AtomicBool::new(false),
            stop_tx: Mutex::new(Some(stop_tx)),
            stop_rx,
            timer_tx,
            timer_rx,
        })
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    pub fn request_poll(&self) -> usize {
        let ticket = self.poll_requested.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(wake) = self.external_stop.get() {
            wake.wake();
        } else {
            self.poll_completed.fetch_max(ticket, Ordering::Release);
        }
        ticket
    }
    pub fn poll_request(&self) -> usize {
        self.poll_requested.load(Ordering::Acquire)
    }
    pub fn acknowledge_poll(&self, ticket: usize) {
        self.poll_completed.fetch_max(ticket, Ordering::Release);
    }
    pub fn polled(&self, ticket: usize) -> bool {
        self.poll_completed.load(Ordering::Acquire) >= ticket
    }
    /// Install the wake used to interrupt the shared readiness waitset.
    /// Can be set at most once.
    pub fn set_external_stop(&self, wake: WakeHandle) {
        assert!(self.external_stop.set(wake).is_ok());
        if self.is_stopped() {
            self.external_stop.get().unwrap().wake();
        }
    }
    pub fn is_idle(&self) -> bool {
        self.active.load(Ordering::Acquire) == 0
    }
    pub fn completion_epoch(&self) -> usize {
        self.completed.load(Ordering::Acquire)
    }
    pub fn timers_enabled(&self) -> bool {
        *self
            .timers_enabled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    pub fn dispatch_due(&self, node: usize, now: callback::time::FrameworkTime) {
        let enabled = self
            .timers_enabled
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *enabled && self.claim_due(node, now) {
            self.trigger(node);
        }
    }
    pub fn quiesce_timers(&self, now: callback::time::FrameworkTime) {
        let mut enabled = self
            .timers_enabled
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *enabled {
            for node in 0..self.nodes.len() {
                if self.claim_due(node, now) {
                    self.trigger(node);
                }
            }
            *enabled = false;
        }
        let _ = self.timer_tx.try_send(());
    }

    pub fn set_deadline(&self, node: usize, time: Option<callback::time::FrameworkTime>) {
        self.nodes[node].deadline.store(
            time.unwrap_or(callback::time::FrameworkTime::INVALID)
                .to_nanoseconds(),
            Ordering::Release,
        );
        let _ = self.timer_tx.try_send(());
    }
    pub fn deadline(&self, node: usize) -> Option<callback::time::FrameworkTime> {
        let time = callback::time::FrameworkTime::from_nanos(
            self.nodes[node].deadline.load(Ordering::Acquire),
        );
        (time != callback::time::FrameworkTime::INVALID).then_some(time)
    }
    pub fn claim_due(&self, node: usize, now: callback::time::FrameworkTime) -> bool {
        let Some(time) = self.deadline(node) else {
            return false;
        };
        time <= now
            && self.nodes[node]
                .deadline
                .compare_exchange(
                    time.to_nanoseconds(),
                    callback::time::FrameworkTime::INVALID.to_nanoseconds(),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
    }

    pub fn request_stop(&self) {
        self.stopped.store(true, Ordering::Release);
        // Disconnecting the sole sender wakes every worker, scheduler, and waiter.
        self.stop_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(wake) = self.external_stop.get() {
            wake.wake();
        }
        let wakers: Vec<_> = self
            .stop_wakers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        for wake in wakers {
            wake.wake();
        }
    }

    /// Register a wakeup invoked when shutdown is requested. Registering after
    /// shutdown wakes immediately.
    pub fn on_stop(&self, wake: WakeHandle) {
        let mut wakers = self.stop_wakers.lock().unwrap_or_else(|p| p.into_inner());
        if self.is_stopped() {
            drop(wakers);
            wake.wake();
        } else {
            wakers.push(wake);
        }
    }

    pub fn waker(self: &Arc<Self>, node: usize) -> WakeHandle {
        Arc::new(NodeWake {
            scheduler: Arc::downgrade(self),
            node,
        })
    }

    pub fn trigger(&self, node: usize) {
        self.notify(node, true);
    }

    fn notify(&self, node: usize, trigger: bool) {
        if self.is_stopped() {
            return;
        }
        let node_state = &self.nodes[node];
        let state = &node_state.state;
        let mut current = state.load(Ordering::Acquire);
        loop {
            // Even a coalesced notification performs a release RMW. This both
            // verifies the node has not changed state and publishes the queue
            // write to the worker's acquire claim of this node.
            let current_state = current & STATE_MASK;
            let ready = node_state.ready(current);
            let next_state = match current_state {
                IDLE => {
                    if trigger {
                        QUEUED
                    } else {
                        IDLE
                    }
                }
                WAITING => {
                    if trigger || ready {
                        QUEUED
                    } else {
                        WAITING
                    }
                }
                RUNNING | READINESS_CHANGED => {
                    if trigger {
                        RETRIGGERED
                    } else if ready {
                        READINESS_CHANGED
                    } else {
                        current_state
                    }
                }
                QUEUED | RETRIGGERED => current_state,
                _ => unreachable!(),
            };
            let next = (current & !STATE_MASK) | next_state;
            let new_work = next_state == QUEUED && current_state != QUEUED;
            if new_work {
                self.active.fetch_add(1, Ordering::AcqRel);
            }
            match state.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    if next_state == QUEUED && current_state != QUEUED {
                        self.enqueue(node);
                    }
                    return;
                }
                Err(actual) => {
                    if new_work {
                        self.active.fetch_sub(1, Ordering::AcqRel);
                    }
                    current = actual;
                }
            }
        }
    }

    fn required_input_arrived(&self, node: usize, slot: usize, trigger: bool) {
        if self.is_stopped() {
            return;
        }
        let node_state = &self.nodes[node];
        let state = &node_state.state;
        let bit = 1usize << (READY_SHIFT as usize + slot);
        let mut current = state.load(Ordering::Acquire);
        loop {
            let current_state = current & STATE_MASK;
            let with_bit = current | bit;
            let ready = node_state.ready(with_bit);
            let next_state = if !ready {
                current_state
            } else if trigger {
                match current_state {
                    IDLE | WAITING => QUEUED,
                    RUNNING | READINESS_CHANGED => RETRIGGERED,
                    QUEUED | RETRIGGERED => current_state,
                    _ => unreachable!(),
                }
            } else {
                match current_state {
                    IDLE => IDLE,
                    WAITING => QUEUED,
                    RUNNING | READINESS_CHANGED => READINESS_CHANGED,
                    QUEUED | RETRIGGERED => current_state,
                    _ => unreachable!(),
                }
            };
            let next = (with_bit & !STATE_MASK) | next_state;
            let new_work = next_state == QUEUED && current_state != QUEUED;
            if new_work {
                self.active.fetch_add(1, Ordering::AcqRel);
            }
            match state.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    if next_state == QUEUED && current_state != QUEUED {
                        self.enqueue(node);
                    }
                    return;
                }
                Err(actual) => {
                    if new_work {
                        self.active.fetch_sub(1, Ordering::AcqRel);
                    }
                    current = actual;
                }
            }
        }
    }

    fn trigger_if_ready(&self, node: usize) {
        if self.is_stopped() {
            return;
        }
        let state = &self.nodes[node];
        let current = state.state.load(Ordering::Acquire);
        if state.ready(current) {
            self.notify(node, true);
        } else {
            // Preserve release semantics for the queued message without scheduling.
            self.notify(node, false);
        }
    }

    fn required_input_cleared(&self, node: usize, slot: usize) {
        self.required_inputs_prepared(node, 1usize << slot);
    }

    fn required_inputs_prepared(&self, node: usize, slot_mask: usize) {
        if slot_mask == 0 {
            return;
        }
        let state = &self.nodes[node].state;
        let mask = slot_mask << READY_SHIFT;
        let current = state.load(Ordering::Acquire);
        if current & mask == 0 {
            return;
        }
        state.fetch_and(!mask, Ordering::AcqRel);
    }

    fn enqueue(&self, node: usize) {
        // At most one queue entry per node. Running nodes do not occupy the
        // queue, so a queue sized for its pool's node count cannot overflow.
        self.pools[self.nodes[node].pool.as_usize()]
            .work_tx
            .try_send(node)
            .expect("duplicate node scheduling");
    }

    pub fn claim(&self, node: usize) {
        let state = &self.nodes[node].state;
        let mut current = state.load(Ordering::Acquire);
        loop {
            assert_eq!(current & STATE_MASK, QUEUED);
            let next = (current & !STATE_MASK) | RUNNING;
            match state.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn finish(&self, node: usize, executed: bool) {
        let node_state = &self.nodes[node];
        let state = &node_state.state;
        let mut current = state.load(Ordering::Acquire);
        loop {
            let current_state = current & STATE_MASK;
            let ready = node_state.ready(current);
            let next_state = match current_state {
                RUNNING => {
                    if executed {
                        IDLE
                    } else {
                        WAITING
                    }
                }
                READINESS_CHANGED => {
                    if executed {
                        IDLE
                    } else if ready {
                        QUEUED
                    } else {
                        WAITING
                    }
                }
                RETRIGGERED => {
                    if ready {
                        QUEUED
                    } else {
                        WAITING
                    }
                }
                _ => unreachable!("node must be running when released"),
            };
            let next = (current & !STATE_MASK) | next_state;
            match state.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    if next_state == QUEUED {
                        self.enqueue(node);
                    } else {
                        self.completed.fetch_add(1, Ordering::AcqRel);
                        self.active.fetch_sub(1, Ordering::AcqRel);
                    }
                    return;
                }
                Err(actual) => current = actual,
            }
        }
    }
}

struct NodeWake {
    scheduler: Weak<Scheduler>,
    node: usize,
}
impl Wake for NodeWake {
    fn readiness_changed(&self) {
        if let Some(scheduler) = self.scheduler.upgrade() {
            scheduler.notify(self.node, false);
        }
    }
    fn wake(&self) {
        if let Some(scheduler) = self.scheduler.upgrade() {
            scheduler.trigger(self.node);
        }
    }
    fn trigger_if_ready(&self) {
        if let Some(scheduler) = self.scheduler.upgrade() {
            scheduler.trigger_if_ready(self.node);
        }
    }
    fn required_input_arrived(&self, slot: usize, trigger: bool) {
        if let Some(scheduler) = self.scheduler.upgrade() {
            scheduler.required_input_arrived(self.node, slot, trigger);
        }
    }
    fn required_input_cleared(&self, slot: usize) {
        if let Some(scheduler) = self.scheduler.upgrade() {
            scheduler.required_input_cleared(self.node, slot);
        }
    }
    fn required_inputs_prepared(&self, slot_mask: usize) {
        if let Some(scheduler) = self.scheduler.upgrade() {
            scheduler.required_inputs_prepared(self.node, slot_mask);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readiness_changes_resume_only_an_outstanding_trigger() {
        let pools = ThreadPoolConfigList::try_from([1]).unwrap();
        let scheduler = Scheduler::new(&[CallbackSchedule::input_triggered()], &pools, &[0]);
        let wake = scheduler.waker(0);
        wake.readiness_changed();
        assert!(scheduler.pools[0].work_rx.is_empty());
        wake.wake();
        let node = scheduler.pools[0].work_rx.try_recv().unwrap();
        scheduler.claim(node);
        scheduler.finish(node, false); // Required data is missing.
        wake.readiness_changed();
        assert_eq!(scheduler.pools[0].work_rx.try_recv().unwrap(), node);
        scheduler.claim(node);
        wake.readiness_changed(); // Does not request another run after success.
        scheduler.finish(node, true);
        assert!(scheduler.pools[0].work_rx.is_empty());
        wake.wake();
        let node = scheduler.pools[0].work_rx.try_recv().unwrap();
        scheduler.claim(node);
        wake.readiness_changed(); // Arrival racing the failed readiness check.
        scheduler.finish(node, false);
        assert_eq!(scheduler.pools[0].work_rx.try_recv().unwrap(), node);
        scheduler.claim(node);
        scheduler.finish(node, true);
    }
    #[test]
    fn required_inputs_gate_scheduling_until_all_slots_are_ready() {
        let pools = ThreadPoolConfigList::try_from([1]).unwrap();
        let scheduler = Scheduler::new(&[CallbackSchedule::input_triggered()], &pools, &[2]);
        let wake = scheduler.waker(0);
        wake.required_input_arrived(0, true);
        assert!(scheduler.pools[0].work_rx.is_empty());
        wake.trigger_if_ready();
        assert!(scheduler.pools[0].work_rx.is_empty());
        wake.required_input_arrived(1, true);
        let node = scheduler.pools[0].work_rx.try_recv().unwrap();
        scheduler.claim(node);
        wake.required_inputs_prepared(0b11);
        wake.required_input_arrived(0, true);
        scheduler.finish(node, true);
        assert!(scheduler.pools[0].work_rx.is_empty());
        wake.required_input_arrived(1, true);
        let node = scheduler.pools[0].work_rx.try_recv().unwrap();
        scheduler.claim(node);
        scheduler.finish(node, true);
        assert!(scheduler.pools[0].work_rx.is_empty());
    }

    #[test]
    fn repeated_triggers_coalesce_without_hot_path_allocation() {
        let pools = ThreadPoolConfigList::try_from([2]).unwrap();
        let scheduler = Scheduler::new(&[CallbackSchedule::input_triggered()], &pools, &[0]);
        let wake = scheduler.waker(0);
        assert_no_alloc::assert_no_alloc(|| {
            for _ in 0..100 {
                wake.wake();
                wake.wake();
                let node = scheduler.pools[0].work_rx.try_recv().unwrap();
                scheduler.claim(node);
                wake.wake();
                wake.wake();
                scheduler.finish(node, true);
                let node = scheduler.pools[0].work_rx.try_recv().unwrap();
                scheduler.claim(node);
                scheduler.finish(node, true);
                assert!(scheduler.pools[0].work_rx.is_empty());
            }
        });
    }
}
