//! Combined executor and callback input snapshots for simulation.
use core::fmt;

use callback::Callback;
use callback::time::FrameworkTime;
use callback_graph::PoolIndex;

use crate::SimulationState;
use crate::state::NodeState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulationCallbackState {
    Idle,
    Requested,
    Ready,
    Busy,
}

impl SimulationCallbackState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Requested => "requested",
            Self::Ready => "ready",
            Self::Busy => "busy",
        }
    }
}

fn callback_state(node: &NodeState, now: FrameworkTime) -> SimulationCallbackState {
    if node.busy_until > now {
        SimulationCallbackState::Busy
    } else if node.ready_since.is_some() {
        SimulationCallbackState::Ready
    } else if node.requested {
        SimulationCallbackState::Requested
    } else {
        SimulationCallbackState::Idle
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

#[derive(Clone, Copy)]
pub struct SimulationCallbackSnapshot<'a> {
    pub index: usize,
    pub name: &'a str,
    pub pool: PoolIndex,
    pub state: SimulationCallbackState,
    pub input_requested: bool,
    pub requested: bool,
    pub ready_since: Option<FrameworkTime>,
    pub busy_until: Option<FrameworkTime>,
    pub next_requested: Option<FrameworkTime>,
    callback: &'a dyn Callback,
}

impl<'a> SimulationCallbackSnapshot<'a> {
    pub fn callback(&self) -> &'a dyn Callback {
        self.callback
    }
}

pub struct SimulationCallbackSnapshots<'a, 'graph_storage> {
    state: &'a SimulationState<'graph_storage>,
    next: usize,
}

impl<'a, 'graph_storage> Iterator for SimulationCallbackSnapshots<'a, 'graph_storage> {
    type Item = SimulationCallbackSnapshot<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let index = self.next;
        if index >= self.state.nodes.len() {
            return None;
        }
        self.next += 1;
        let node = &self.state.nodes[index];
        let busy_until = (node.busy_until > self.state.time).then_some(node.busy_until);
        Some(SimulationCallbackSnapshot {
            index,
            name: self.state.names[index].as_str(),
            pool: self.state.schedules[index].pool,
            state: callback_state(node, self.state.time),
            input_requested: node.input_requested,
            requested: node.requested,
            ready_since: node.ready_since,
            busy_until,
            next_requested: node.next,
            callback: self.state.callbacks[index].as_ref(),
        })
    }
}

/// Snapshot of simulation scheduling and callback input state.
///
/// Optional inputs and queue usage are included by default.
pub struct SimulationSnapshot<'a, 'graph_storage> {
    state: &'a SimulationState<'graph_storage>,
    include_optional_inputs: bool,
    include_queue_usage: bool,
}

impl<'a, 'graph_storage> SimulationSnapshot<'a, 'graph_storage> {
    pub(crate) fn new(state: &'a SimulationState<'graph_storage>) -> Self {
        Self {
            state,
            include_optional_inputs: true,
            include_queue_usage: true,
        }
    }

    pub fn current_time(&self) -> FrameworkTime {
        self.state.time
    }

    pub fn step_count(&self) -> usize {
        self.state.step_count().0
    }

    pub fn failed(&self) -> bool {
        self.state.failed
    }

    pub fn include_optional_inputs(mut self, include: bool) -> Self {
        self.include_optional_inputs = include;
        self
    }

    pub fn include_queue_usage(mut self, include: bool) -> Self {
        self.include_queue_usage = include;
        self
    }

    pub fn callbacks(&self) -> SimulationCallbackSnapshots<'a, 'graph_storage> {
        SimulationCallbackSnapshots {
            state: self.state,
            next: 0,
        }
    }
}

impl fmt::Display for SimulationSnapshot<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "simulation time={} steps={} failed={}",
            self.current_time(),
            self.step_count(),
            yes_no(self.failed()),
        )?;
        for callback in self.callbacks() {
            write!(
                f,
                "\n  [{}] \"{}\" pool={} state={} requested={} input_requested={}",
                callback.index,
                callback.name,
                callback.pool.as_usize(),
                callback.state.as_str(),
                yes_no(callback.requested),
                yes_no(callback.input_requested),
            )?;
            if let Some(ready_since) = callback.ready_since {
                write!(f, " ready_since={ready_since}")?;
            }
            if let Some(busy_until) = callback.busy_until {
                write!(f, " busy_until={busy_until}")?;
            }
            match callback.next_requested {
                Some(time) => write!(f, " next_requested={time}")?,
                None => write!(f, " next_requested=none")?,
            }
            write!(
                f,
                "\n{}",
                callback::readiness_snapshot(callback.callback())
                    .include_optional_inputs(self.include_optional_inputs)
                    .include_queue_usage(self.include_queue_usage)
                    .indent(4),
            )?;
        }
        Ok(())
    }
}

impl fmt::Debug for SimulationSnapshot<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use callback_graph::{CallbackSchedule, GraphBuilder};
    use std::time::Duration;

    #[test]
    fn reports_simulation_scheduling_and_callback_state() {
        let mut builder = GraphBuilder::new();
        builder.add_scheduled_callback(
            "tick",
            CallbackSchedule::periodic(Duration::from_secs(10))
                .with_execution_duration(Duration::from_secs(5)),
            || Ok(|_: FrameworkTime| Ok(())),
        );
        let mut state = SimulationState::new(builder.build().unwrap()).unwrap();
        assert_eq!(
            format!("{}", state.snapshot()),
            "simulation time=0.0 steps=0 failed=no\n  [0] \"tick\" pool=0 state=requested requested=yes input_requested=no next_requested=0.0\n    ready (no inputs)"
        );
        state.step().unwrap();
        assert_eq!(
            format!("{}", state.snapshot()),
            "simulation time=5.0 steps=1 failed=no\n  [0] \"tick\" pool=0 state=idle requested=no input_requested=no next_requested=15.0\n    ready (no inputs)"
        );
        state.step().unwrap();
        assert_eq!(
            format!("{}", state.snapshot()),
            "simulation time=15.0 steps=2 failed=no\n  [0] \"tick\" pool=0 state=ready requested=yes input_requested=no ready_since=15.0 next_requested=15.0\n    ready (no inputs)"
        );
    }
}
