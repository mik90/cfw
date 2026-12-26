use crate::{
    FrameworkTime, SimulationConfig,
    callback_execution::{BatchExecutionError, BatchFailure, execute_callback_batch},
    snapshot::SimulationSnapshot,
};
use callback::string_interner::CallbackId;
use callback::wake::Wake;
use callback::{Callback, CallbackInfo, CallbackName};
use callback_graph::{BuiltGraph, CallbackSchedule, GraphMetadata, TimingError};
use std::collections::BTreeMap;
use std::num::Saturating;
use std::sync::Arc;
use std::sync::atomic::Ordering;

struct NoopWake;
impl Wake for NoopWake {
    fn wake(&self) {}
    fn readiness_changed(&self) {}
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
    Plugin(String),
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

pub(crate) struct NodeState {
    pub(crate) input_requested: bool,
    pub(crate) requested: bool,
    pub(crate) runnable_since: Option<FrameworkTime>,
    pub(crate) busy_until: FrameworkTime,
    pub(crate) next: Option<FrameworkTime>,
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
    pub(crate) infos: Vec<CallbackInfo>,
    pub(crate) names: Vec<Arc<CallbackName>>,
    pub(crate) callback_ids: Vec<CallbackId>,
    pub(crate) schedules: Vec<CallbackSchedule>,
    pub(crate) nodes: Vec<NodeState>,
    metadata: GraphMetadata,
    config: SimulationConfig,
    pub(crate) time: FrameworkTime,
    step_count: Saturating<usize>,
    pub(crate) failed: bool,
    actions: BTreeMap<(FrameworkTime, usize), Action<'graph_storage>>,
    action_sequence: usize,
    extensions: Vec<Box<dyn callback_graph::plugin::RuntimeResource + 'graph_storage>>,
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
        let extensions = parts.runtimes;
        let mut state = Self {
            timers: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            callbacks: Vec::new(),
            infos: Vec::new(),
            names: Vec::new(),
            callback_ids: Vec::new(),
            schedules: Vec::new(),
            nodes: Vec::new(),
            metadata: parts.metadata,
            time: config.start_time,
            config,
            step_count: Saturating(0),
            failed: false,
            actions: BTreeMap::new(),
            action_sequence: 0,
            extensions,
        };
        let noop_wake: callback::wake::WakeHandle = Arc::new(NoopWake);
        for mut node in parts.callbacks {
            if node.schedule.period.is_some_and(|period| period.is_zero()) {
                return Err(StepError::InvalidConfig(format!(
                    "callback '{}' has a zero period",
                    node.name
                )));
            }
            if !node.schedule.has_execution_duration() {
                return Err(StepError::Timing {
                    callback: node.name.as_ref().to_string(),
                    source: TimingError::MissingDuration,
                });
            }
            let required = node.info.required_input_slots;
            if required > callback::MAX_REQUIRED_INPUTS {
                return Err(StepError::InvalidConfig(
                    callback_graph::GraphBuildError::TooManyRequiredInputs {
                        callback: node.name.as_ref().clone(),
                        count: required,
                        max: callback::MAX_REQUIRED_INPUTS,
                    }
                    .to_string(),
                ));
            }
            if !node
                .schedule
                .is_ever_runnable(node.info.has_triggering_inputs)
            {
                return Err(StepError::InvalidConfig(
                    callback_graph::GraphBuildError::NeverRuns(node.name.as_ref().clone())
                        .to_string(),
                ));
            }
            if !state
                .config
                .virtual_pool_threads
                .contains(node.schedule.pool)
            {
                return Err(StepError::InvalidConfig(format!(
                    "callback '{}' references missing pool {}",
                    node.name.as_str(),
                    node.schedule.pool
                )));
            }
            node.callback.set_waker(noop_wake.clone());
            let input_requested = node.callback.has_pending_triggering_inputs();
            let requested = node.schedule.run_on_start || input_requested;
            let next = if node.schedule.run_on_start {
                Some(state.time)
            } else {
                node.schedule
                    .next_after(state.time)
                    .map_err(|source| StepError::Timing {
                        callback: node.name.as_ref().to_string(),
                        source,
                    })?
            };
            state.nodes.push(NodeState {
                input_requested,
                requested,
                runnable_since: None,
                busy_until: state.time,
                next,
            });
            let callback_id = state
                .metadata
                .callback_names
                .lookup_by_value(node.name.as_str())
                .expect("built graph interns every callback name");
            state.callback_ids.push(callback_id);
            state.names.push(node.name);
            state.infos.push(node.info);
            state.schedules.push(node.schedule);
            state.callbacks.push(node.callback);
        }
        Ok(state)
    }

    pub fn current_time(&self) -> FrameworkTime {
        self.time
    }
    pub fn snapshot(&self) -> SimulationSnapshot<'_, 'graph_storage> {
        SimulationSnapshot::new(self)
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

    pub(crate) fn polls_external_events(&self) -> bool {
        self.config.poll_external_events
    }

    fn process_events(&mut self, inject_due: bool) -> Result<(), StepError> {
        let now = self.time;
        if inject_due {
            for resource in &mut self.extensions {
                if let Some(extension) = resource.simulation() {
                    extension.inject_due(now).map_err(StepError::Plugin)?;
                }
            }
        }
        if self.polls_external_events() {
            for resource in &mut self.extensions {
                if let Some(extension) = resource.simulation() {
                    extension.poll_external(now).map_err(StepError::Plugin)?;
                }
            }
        }
        Ok(())
    }

    /// Access a transport plugin's simulation state by its key.
    pub fn extension_mut_by_key<'a>(
        &'a mut self,
        key: &'static str,
    ) -> Option<&'a mut dyn callback_graph::plugin::SimulationExtension> {
        self.extensions
            .iter_mut()
            .filter_map(|resource| resource.simulation())
            .find(|extension| extension.key() == key)
    }

    /// Endpoint descriptors recorded by a callback, for plugin test helpers.
    pub fn callback_endpoints(
        &self,
        callback: &str,
    ) -> Option<Vec<callback::execution_log_schema::EndpointDescriptor>> {
        let index = self
            .names
            .iter()
            .position(|name| name.as_str() == callback)?;
        self.infos
            .get(index)
            .map(|info| info.recording_endpoints.clone())
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }

    fn refresh(&mut self) {
        let timers = self.timers.load(Ordering::Acquire);
        for index in 0..self.nodes.len() {
            let input_pending = self.callbacks[index].has_pending_triggering_inputs();
            let node = &mut self.nodes[index];
            node.input_requested |= input_pending;
            if !timers {
                node.next = None;
                node.requested = node.input_requested;
            }
            node.requested |= input_pending || node.next.is_some_and(|next| next <= self.time);
            if node.requested
                && node.busy_until <= self.time
                && self.callbacks[index].required_inputs_available()
            {
                node.runnable_since.get_or_insert(self.time);
            } else {
                node.runnable_since = None;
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
        self.process_events(true)?;
        self.refresh();
        let mut candidates: Vec<_> = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| node.runnable_since.map(|since| (since, index)))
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
            self.nodes[index].runnable_since = None;
        }
        let mut batch = Vec::new();
        for (index, callback) in self.callbacks.iter_mut().enumerate() {
            if let Some(position) = rank[index] {
                batch.push((position, index, callback.as_mut()));
            }
        }
        batch.sort_by_key(|(position, _, _)| *position);
        let stop_signal = callback::executor::NoopStopSignal;
        let metadata = &self.metadata;
        let names = &self.names;
        let callback_ids = &self.callback_ids;
        let time = self.time;
        let (executed, timing) = execute_callback_batch(
            batch.into_iter().map(|(_, index, callback)| {
                let context =
                    metadata.context(time, &names[index], callback_ids[index], &stop_signal);
                (index, context, callback)
            }),
            self.config.node_executor_thread_count,
            |executed| {
                // Validate the whole batch's timing before publishing any outputs.
                let mut timing = Vec::with_capacity(executed.len());
                for &index in executed {
                    let finish = self
                        .time
                        .checked_add_duration(self.schedules[index].duration().map_err(
                            |source| StepError::Timing {
                                callback: self.names[index].as_ref().to_string(),
                                source,
                            },
                        )?)
                        .ok_or_else(|| StepError::Timing {
                            callback: self.names[index].as_ref().to_string(),
                            source: TimingError::Overflow,
                        })?;
                    let next = if self.timers.load(Ordering::Acquire) {
                        self.schedules[index].next_after(finish).map_err(|source| {
                            StepError::Timing {
                                callback: self.names[index].as_ref().to_string(),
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
                callback: self.names[index].as_ref().to_string(),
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
        self.process_events(false)?;
        self.refresh();
        let free = self.free_threads();
        let runnable = self.nodes.iter().enumerate().any(|(index, node)| {
            node.runnable_since.is_some() && free[self.schedules[index].pool.as_usize()] != 0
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
            node.runnable_since.is_some() && free[self.schedules[index].pool.as_usize()] != 0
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
