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
    Runnable,
    Busy,
}

impl SimulationCallbackState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Requested => "requested",
            Self::Runnable => "runnable",
            Self::Busy => "busy",
        }
    }
}

fn callback_state(node: &NodeState, now: FrameworkTime) -> SimulationCallbackState {
    if node.busy_until > now {
        SimulationCallbackState::Busy
    } else if node.runnable_since.is_some() {
        SimulationCallbackState::Runnable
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
    pub runnable_since: Option<FrameworkTime>,
    pub busy_until: Option<FrameworkTime>,
    /// Time until the next requested timed execution, relative to snapshot time.
    pub next_requested_in: Option<FrameworkTime>,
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
            runnable_since: node.runnable_since,
            busy_until,
            next_requested_in: node.next.map(|next| {
                FrameworkTime::from_nanos(
                    next.to_nanoseconds()
                        .saturating_sub(self.state.time.to_nanoseconds())
                        .max(0),
                )
            }),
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
    color: bool,
}

impl<'a, 'graph_storage> SimulationSnapshot<'a, 'graph_storage> {
    pub(crate) fn new(state: &'a SimulationState<'graph_storage>) -> Self {
        Self {
            state,
            include_optional_inputs: true,
            include_queue_usage: true,
            color: true,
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

    /// Enable or disable ANSI colors in callback names.
    pub fn color(mut self, color: bool) -> Self {
        self.color = color;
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
        let style = callback::SnapshotStyle::new(self.color);
        write!(f, "simulation time=")?;
        style.write_value(f, self.current_time())?;
        write!(f, " steps=")?;
        style.write_value(f, self.step_count())?;
        write!(f, " failed=")?;
        style.write_value(f, yes_no(self.failed()))?;
        for callback in self.callbacks() {
            write!(f, "\n  [{}] ", callback.index)?;
            style.write_callback_name(f, callback.name)?;
            write!(f, " pool=")?;
            style.write_value(f, callback.pool.as_usize())?;
            write!(f, " state=")?;
            style.write_value(f, callback.state.as_str())?;
            write!(f, " requested=")?;
            style.write_value(f, yes_no(callback.requested))?;
            write!(f, " input_requested=")?;
            style.write_value(f, yes_no(callback.input_requested))?;
            if let Some(runnable_since) = callback.runnable_since {
                write!(f, " runnable_since=")?;
                style.write_timestamp(f, runnable_since)?;
            }
            if let Some(busy_until) = callback.busy_until {
                write!(f, " busy_until=")?;
                style.write_timestamp(f, busy_until)?;
            }
            write!(f, " next_requested_in=")?;
            match callback.next_requested_in {
                Some(time) => style.write_timestamp(f, time)?,
                None => style.write_value(f, "none")?,
            }
            write!(
                f,
                "\n{}",
                callback::readiness_snapshot(callback.callback())
                    .include_optional_inputs(self.include_optional_inputs)
                    .include_queue_usage(self.include_queue_usage)
                    .color(self.color)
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
            format!("{}", state.snapshot().color(false)),
            "simulation time=0 steps=0 failed=no\n  [0] \"tick\" pool=0 state=requested requested=yes input_requested=no next_requested_in=0\n    ready (no inputs)"
        );
        state.step().unwrap();
        assert_eq!(
            format!("{}", state.snapshot().color(false)),
            "simulation time=5 steps=1 failed=no\n  [0] \"tick\" pool=0 state=idle requested=no input_requested=no next_requested_in=10\n    ready (no inputs)"
        );
        state.step().unwrap();
        assert_eq!(
            format!("{}", state.snapshot().color(false)),
            "simulation time=15 steps=2 failed=no\n  [0] \"tick\" pool=0 state=runnable requested=yes input_requested=no runnable_since=15 next_requested_in=0\n    ready (no inputs)"
        );
    }

    #[test]
    fn colors_callback_names_when_enabled() {
        let mut builder = GraphBuilder::new();
        builder.add_scheduled_callback(
            "tick",
            CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
            || Ok(|_: FrameworkTime| Ok(())),
        );
        let state = SimulationState::new(builder.build().unwrap()).unwrap();
        let snapshot = format!("{}", state.snapshot().color(true));
        assert!(snapshot.contains("  [0] \"\x1b[1m\x1b[33mtick\x1b[0m\" pool=\x1b[1m0\x1b[0m state=\x1b[1mrequested\x1b[0m"));
    }
}
