use crate::{
    FrameworkTime, SimulationConfig,
    callback_execution::{BatchExecutionError, BatchFailure, execute_callback_batch},
};
use callback::Callback;
use callback::wake::Wake;
use callback_graph::{BuiltGraph, CallbackSchedule, GraphMetadata, TimingError};
use std::collections::BTreeMap;
use std::num::Saturating;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const TRIGGER: u8 = 1;
const READINESS: u8 = 2;
struct Notification(AtomicU8);
impl Wake for Notification {
    fn wake(&self) {
        self.0.fetch_or(TRIGGER, Ordering::Release);
    }
    fn readiness_changed(&self) {
        self.0.fetch_or(READINESS, Ordering::Release);
    }
}

#[derive(Debug)]
pub enum StepError {
    InvalidConfig(String),
    Callback {
        callback: String,
        failure: BatchFailure,
    },
    Timing {
        callback: String,
        source: TimingError,
    },
    Panicked,
    Poisoned,
    Action(String),
    PastAction,
    UnknownEventChannel(String),
    Iox2Event(String),
    StepLimitExceeded,
}
impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "simulation error: {self:?}")
    }
}
impl std::error::Error for StepError {}

#[derive(Debug)]
pub struct StepResult {
    pub before: FrameworkTime,
    pub after: FrameworkTime,
    /// Callback indices in deterministic scheduling/commit order.
    pub executed: Vec<usize>,
    /// No runnable work or future simulated event. External inputs may wake it.
    pub idle: bool,
}

struct NodeState {
    input_requested: bool,
    requested: bool,
    ready_since: Option<FrameworkTime>,
    busy_until: FrameworkTime,
    next: Option<FrameworkTime>,
}

enum Action<'graph_storage> {
    Once(Box<dyn FnOnce(FrameworkTime) -> Result<(), String> + Send + 'graph_storage>),
    Stream(
        Box<
            dyn FnMut(FrameworkTime) -> Result<Option<FrameworkTime>, String>
                + Send
                + 'graph_storage,
        >,
    ),
}

/// Borrowed, discrete-event simulation with deterministic batch commits.
/// A failed step poisons the session: callback state and consumed inputs cannot
/// be rolled back. Retained message handles remain valid for their storage borrow.
pub struct SimulationState<'graph_storage> {
    timers: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) callbacks: Vec<Box<dyn Callback + 'graph_storage>>,
    pub(crate) names: Vec<String>,
    schedules: Vec<CallbackSchedule>,
    nodes: Vec<NodeState>,
    notifications: Vec<Arc<Notification>>,
    metadata: GraphMetadata,
    config: SimulationConfig,
    pub(crate) time: FrameworkTime,
    step_count: Saturating<usize>,
    pub(crate) failed: bool,
    actions: BTreeMap<(FrameworkTime, usize), Action<'graph_storage>>,
    action_sequence: usize,
    #[cfg(feature = "iceoryx2")]
    pub(crate) sources: Vec<callback::iox2::Iox2EventSource<'graph_storage>>,
    /// Notifications queued for playback at their recorded time.
    #[cfg(feature = "iceoryx2")]
    pub(crate) pending_events:
        BTreeMap<(FrameworkTime, usize), (callback::ChannelName, callback::iox2::EventRecord)>,
    #[cfg(feature = "iceoryx2")]
    pub(crate) pending_event_sequence: usize,
}

impl<'graph_storage> SimulationState<'graph_storage> {
    pub fn new(graph: BuiltGraph<'graph_storage>) -> Result<Self, StepError> {
        Self::with_config(graph, SimulationConfig::default())
    }

    pub fn with_config(
        graph: BuiltGraph<'graph_storage>,
        config: SimulationConfig,
    ) -> Result<Self, StepError> {
        if config.virtual_pool_threads.is_empty() || config.start_time == FrameworkTime::INVALID {
            return Err(StepError::InvalidConfig(
                "at least one virtual pool and a valid start time are required".into(),
            ));
        }
        let parts = graph.into_parts();
        if !parts.foreign_sources.is_empty() {
            return Err(StepError::InvalidConfig(
                "graph declares live foreign input sources; build a simulation graph with an injection publisher instead"
                    .into(),
            ));
        }
        let mut state = Self {
            timers: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            callbacks: Vec::new(),
            names: Vec::new(),
            schedules: Vec::new(),
            nodes: Vec::new(),
            notifications: Vec::new(),
            metadata: parts.metadata,
            time: config.start_time,
            config,
            step_count: Saturating(0),
            failed: false,
            actions: BTreeMap::new(),
            action_sequence: 0,
            #[cfg(feature = "iceoryx2")]
            sources: parts.sources,
            #[cfg(feature = "iceoryx2")]
            pending_events: BTreeMap::new(),
            #[cfg(feature = "iceoryx2")]
            pending_event_sequence: 0,
        };
        for mut node in parts.callbacks {
            if node.schedule.period.is_some_and(|period| period.is_zero()) {
                return Err(StepError::InvalidConfig(format!(
                    "callback '{}' has a zero period",
                    node.name
                )));
            }
            if !node.schedule.has_execution_duration() {
                return Err(StepError::Timing {
                    callback: node.name.to_string(),
                    source: TimingError::MissingDuration,
                });
            }
            if !node
                .schedule
                .is_ever_runnable(node.callback.has_triggering_inputs())
            {
                return Err(StepError::InvalidConfig(
                    callback_graph::GraphBuildError::NeverRuns(node.name).to_string(),
                ));
            }
            if !state
                .config
                .virtual_pool_threads
                .contains(node.schedule.pool)
            {
                return Err(StepError::InvalidConfig(format!(
                    "callback '{}' references missing pool {}",
                    node.name, node.schedule.pool
                )));
            }
            let notification = Arc::new(Notification(AtomicU8::new(0)));
            node.callback.set_waker(notification.clone());
            let input_requested = node.callback.has_pending_inputs();
            let requested = node.schedule.run_on_start || input_requested;
            let next = if node.schedule.run_on_start {
                Some(state.time)
            } else {
                node.schedule
                    .next_after(state.time)
                    .map_err(|source| StepError::Timing {
                        callback: node.name.to_string(),
                        source,
                    })?
            };
            state.nodes.push(NodeState {
                input_requested,
                requested,
                ready_since: None,
                busy_until: state.time,
                next,
            });
            state.notifications.push(notification);
            state.names.push(node.name.to_string());
            state.schedules.push(node.schedule);
            state.callbacks.push(node.callback);
        }
        Ok(state)
    }

    pub fn current_time(&self) -> FrameworkTime {
        self.time
    }
    pub fn metadata(&self) -> &GraphMetadata {
        &self.metadata
    }
    pub fn step_count(&self) -> Saturating<usize> {
        self.step_count
    }

    /// Actions at equal timestamps execute in insertion order, before selecting
    /// the callback batch. Scheduling in the past is rejected.
    pub fn schedule_at(
        &mut self,
        at: FrameworkTime,
        action: impl FnOnce(FrameworkTime) -> Result<(), String> + Send + 'graph_storage,
    ) -> Result<(), StepError> {
        self.insert_action(at, Action::Once(Box::new(action)))
    }

    /// Run a streaming input driver at `at`. Returning a strictly later timestamp
    /// reschedules it before time advancement is calculated; None signals EOF.
    pub fn schedule_stream(
        &mut self,
        at: FrameworkTime,
        action: impl FnMut(FrameworkTime) -> Result<Option<FrameworkTime>, String>
        + Send
        + 'graph_storage,
    ) -> Result<(), StepError> {
        self.insert_action(at, Action::Stream(Box::new(action)))
    }
    fn insert_action(
        &mut self,
        at: FrameworkTime,
        action: Action<'graph_storage>,
    ) -> Result<(), StepError> {
        if self.failed {
            return Err(StepError::Poisoned);
        }
        if at < self.time {
            return Err(StepError::PastAction);
        }
        let sequence = self.action_sequence;
        self.action_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| StepError::InvalidConfig("action sequence exhausted".into()))?;
        self.actions.insert((at, sequence), action);
        Ok(())
    }

    pub fn step(&mut self) -> Result<StepResult, StepError> {
        if self.failed {
            return Err(StepError::Poisoned);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.step_inner()))
            .unwrap_or(Err(StepError::Panicked));
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    #[cfg(feature = "log_simulation")]
    pub(crate) fn timer_control(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.timers.clone()
    }

    pub fn run_until_idle(&mut self, max_steps: usize) -> Result<Vec<StepResult>, StepError> {
        let mut steps = Vec::new();
        for _ in 0..max_steps {
            let step = self.step()?;
            let idle = step.idle;
            steps.push(step);
            if idle {
                return Ok(steps);
            }
        }
        Err(StepError::StepLimitExceeded)
    }

    fn poll_events(&mut self) -> Result<(), StepError> {
        #[cfg(feature = "iceoryx2")]
        if self.config.poll_external_events {
            let now = self.time;
            for source in &mut self.sources {
                let mut observed = false;
                source
                    .listener
                    .try_wait(|activation| {
                        let _ = source.sink.publish(callback::iox2::EventRecord {
                            event_id: activation.id,
                            count: activation.count,
                        });
                        observed = true;
                    })
                    .map_err(|e| StepError::Iox2Event(e.to_string()))?;
                if observed {
                    source.sink.flush(now);
                }
            }
        }
        Ok(())
    }

    /// Play back notifications queued by `schedule_event` at their due time.
    #[cfg(feature = "iceoryx2")]
    fn inject_due_events(&mut self) -> Result<(), StepError> {
        while self
            .pending_events
            .first_key_value()
            .is_some_and(|((at, _), _)| *at <= self.time)
        {
            let ((at, _), (channel, record)) = self
                .pending_events
                .pop_first()
                .expect("checked a pending event exists");
            let source = self
                .sources
                .iter_mut()
                .find(|source| source.mirror == channel)
                .ok_or_else(|| StepError::UnknownEventChannel(channel.to_string()))?;
            let _ = source.sink.publish(record);
            source.sink.flush(at);
        }
        Ok(())
    }

    fn refresh(&mut self) {
        let timers = self.timers.load(Ordering::Acquire);
        for (index, node) in self.nodes.iter_mut().enumerate() {
            let notification = self.notifications[index].0.swap(0, Ordering::AcqRel);
            node.input_requested |= notification & TRIGGER != 0;
            if !timers {
                node.next = None;
                node.requested = node.input_requested;
            }
            node.requested |=
                notification & TRIGGER != 0 || node.next.is_some_and(|next| next <= self.time);
            if node.requested
                && node.busy_until <= self.time
                && self.callbacks[index].required_inputs_available()
            {
                node.ready_since.get_or_insert(self.time);
            } else {
                node.ready_since = None;
            }
        }
    }

    fn free_threads(&self) -> Vec<usize> {
        let mut free = self
            .config
            .virtual_pool_threads
            .iter_indexed()
            .map(|(_, config)| config.thread_count().get())
            .collect::<Vec<_>>();
        for (node, schedule) in self.nodes.iter().zip(&self.schedules) {
            if node.busy_until > self.time {
                free[schedule.pool.as_usize()] -= 1;
            }
        }
        free
    }

    fn step_inner(&mut self) -> Result<StepResult, StepError> {
        let before = self.time;
        while self
            .actions
            .first_key_value()
            .is_some_and(|((at, _), _)| *at <= self.time)
        {
            let ((at, _), action) = self.actions.pop_first().unwrap();
            match action {
                Action::Once(action) => action(at).map_err(StepError::Action)?,
                Action::Stream(mut action) => {
                    if let Some(next) = action(at).map_err(StepError::Action)? {
                        if next <= self.time {
                            return Err(StepError::Action(
                                "streaming action must return a future timestamp".into(),
                            ));
                        }
                        self.insert_action(next, Action::Stream(action))?;
                    }
                }
            }
        }
        #[cfg(feature = "iceoryx2")]
        self.inject_due_events()?;
        self.poll_events()?;
        self.refresh();
        let mut candidates: Vec<_> = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| node.ready_since.map(|since| (since, index)))
            .collect();
        candidates.sort_unstable();
        let mut free = self.free_threads();
        let mut selected = Vec::new();
        for (_, index) in candidates {
            let pool = self.schedules[index].pool.as_usize();
            if free[pool] != 0 {
                free[pool] -= 1;
                selected.push(index);
            }
        }
        let mut rank = vec![None; self.callbacks.len()];
        for (position, &index) in selected.iter().enumerate() {
            rank[index] = Some(position);
            self.nodes[index].ready_since = None;
        }
        let mut batch = Vec::new();
        for (index, callback) in self.callbacks.iter_mut().enumerate() {
            if let Some(position) = rank[index] {
                batch.push((position, index, callback.as_mut()));
            }
        }
        batch.sort_by_key(|(position, _, _)| *position);
        let (executed, timing) = execute_callback_batch(
            batch
                .into_iter()
                .map(|(_, index, callback)| (index, callback)),
            &self.metadata.context(self.time),
            self.config.node_executor_thread_count,
            |executed| {
                // Validate the whole batch's timing before publishing any outputs.
                let mut timing = Vec::with_capacity(executed.len());
                for &index in executed {
                    let finish = self
                        .time
                        .checked_add_duration(self.schedules[index].duration().map_err(
                            |source| StepError::Timing {
                                callback: self.names[index].clone(),
                                source,
                            },
                        )?)
                        .ok_or_else(|| StepError::Timing {
                            callback: self.names[index].clone(),
                            source: TimingError::Overflow,
                        })?;
                    let next = if self.timers.load(Ordering::Acquire) {
                        self.schedules[index].next_after(finish).map_err(|source| {
                            StepError::Timing {
                                callback: self.names[index].clone(),
                                source,
                            }
                        })?
                    } else {
                        None
                    };
                    timing.push((finish, next));
                }
                Ok(timing)
            },
        )
        .map_err(|error| match error {
            BatchExecutionError::Callback { index, failure } => StepError::Callback {
                callback: self.names[index].clone(),
                failure,
            },
            BatchExecutionError::BeforeCommit(error) => error,
        })?;
        for (&index, (finish, next)) in executed.iter().zip(timing) {
            self.nodes[index].requested = false;
            self.nodes[index].input_requested = false;
            self.nodes[index].busy_until = finish;
            self.nodes[index].next = next;
        }
        self.poll_events()?;
        self.refresh();
        let free = self.free_threads();
        let runnable = self.nodes.iter().enumerate().any(|(index, node)| {
            node.ready_since.is_some() && free[self.schedules[index].pool.as_usize()] != 0
        });
        let next = self
            .nodes
            .iter()
            .flat_map(|node| [Some(node.busy_until), node.next])
            .flatten()
            .chain(self.actions.first_key_value().map(|((at, _), _)| *at))
            .filter(|&time| time > self.time)
            .min();
        if !runnable && let Some(next) = next {
            self.time = next;
        }
        self.refresh();
        let free = self.free_threads();
        let runnable = self.nodes.iter().enumerate().any(|(index, node)| {
            node.ready_since.is_some() && free[self.schedules[index].pool.as_usize()] != 0
        });
        let future = !self.actions.is_empty()
            || self.nodes.iter().any(|node| {
                node.busy_until > self.time || node.next.is_some_and(|next| next > self.time)
            });
        self.step_count += Saturating(1);
        Ok(StepResult {
            before,
            after: self.time,
            executed,
            idle: !runnable && !future,
        })
    }
}
