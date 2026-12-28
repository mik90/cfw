//! Graph capture planning before arena allocation.
//!
//! ```
//! use logging::{GraphCapturePlan, CaptureOptions};
//! use callback_graph::GraphPlan;
//!
//! let mut plan = GraphPlan::default();
//! // Register callbacks and their channel overrides here.
//! let captures = GraphCapturePlan::declare(
//!     &mut plan, &CaptureOptions::new(16).exclude("diagnostics"),
//! )?;
//! let storage = plan.allocate()?;
//! let bindings = storage.bind()?;
//! let captures = captures.bind(&bindings)?;
//! // Pass captures to LoggingScope; retain storage until execution and logging end.
//! # Ok::<(), callback_graph::BuildError>(())
//! ```
use crate::Capture;
use callback::execution_log_schema::EXECUTION_LOG_CHANNEL;
use callback_graph::{BuildError, GraphBindings, GraphPlan, capture::CapturePlan};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct CaptureOptions {
    pub capacity: usize,
    pub excluded_channels: HashSet<callback::ChannelName>,
    /// Declared channels request logger execution when they have pending messages.
    pub triggering: bool,
    /// Size each capture from its channel's publishers: one step for triggering
    /// channels, two steps for loopbacks.
    pub auto_capacity: bool,
    /// Channels written by logging callbacks. They are captured but never trigger.
    pub loopback_channels: HashSet<callback::ChannelName>,
}
impl CaptureOptions {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            excluded_channels: HashSet::new(),
            triggering: false,
            auto_capacity: false,
            loopback_channels: HashSet::new(),
        }
    }
    /// Options for an input-driven simulation logger. Triggering captures hold
    /// one step of all their publishers' outputs; loopback captures hold two
    /// steps and never wake the logger.
    pub fn simulation() -> Self {
        Self {
            capacity: 1,
            excluded_channels: HashSet::new(),
            triggering: true,
            auto_capacity: true,
            loopback_channels: HashSet::from([callback::ChannelName::new(EXECUTION_LOG_CHANNEL)]),
        }
    }
    /// Exclude a resolved channel name, including any callback-instance override.
    pub fn exclude(mut self, channel: impl Into<callback::ChannelName>) -> Self {
        self.excluded_channels.insert(channel.into());
        self
    }
    /// Mark a channel as a logging loopback: capture it, but never let it request
    /// logger execution. Automatic sizing gives it two steps of capacity.
    pub fn loopback(mut self, channel: impl Into<callback::ChannelName>) -> Self {
        self.loopback_channels.insert(channel.into());
        self
    }
    /// Override whether captures request logger execution.
    pub fn triggering(mut self, triggering: bool) -> Self {
        self.triggering = triggering;
        self
    }
    fn is_loopback(&self, channel: &callback::ChannelName) -> bool {
        self.loopback_channels.contains(channel) || channel.as_str() == EXECUTION_LOG_CHANNEL
    }
}

pub struct GraphCapturePlan {
    inner: CapturePlan,
}
impl GraphCapturePlan {
    /// Register all callbacks first. Each discovered data channel gets one capture.
    pub fn declare(plan: &mut GraphPlan, options: &CaptureOptions) -> Result<Self, BuildError> {
        let channels: Vec<_> = plan
            .loggable_channels()
            .filter(|name| !options.excluded_channels.contains(*name))
            .map(callback::ChannelName::new)
            .collect();
        let mut capacities = HashMap::with_capacity(channels.len());
        for channel in &channels {
            let step_capacity = if options.auto_capacity {
                let topology = plan
                    .channel_topology(channel.as_str())
                    .ok_or_else(|| BuildError(format!("unknown capture channel '{channel}'")))?;
                topology
                    .publishers
                    .iter()
                    .try_fold(0usize, |sum, &capacity| {
                        sum.checked_add(capacity).ok_or_else(|| {
                            BuildError(format!(
                                "capture publisher capacity overflow on '{channel}'"
                            ))
                        })
                    })?
                    .max(1)
            } else {
                options.capacity
            };
            let capacity = if options.auto_capacity && options.is_loopback(channel) {
                step_capacity.checked_mul(2).ok_or_else(|| {
                    BuildError(format!("loopback capture capacity overflow on '{channel}'"))
                })?
            } else {
                step_capacity
            };
            capacities.insert(channel.clone(), capacity);
        }
        let inner = plan.declare_captures(
            &options.excluded_channels,
            |channel| {
                capacities
                    .get(channel)
                    .copied()
                    .ok_or_else(|| BuildError(format!("missing capture capacity for '{channel}'")))
            },
            |channel| options.triggering && !options.is_loopback(channel),
        )?;
        Ok(Self { inner })
    }
    pub fn channels(&self) -> &[callback::ChannelName] {
        self.inner.channels()
    }
    pub fn bind<'a>(self, bindings: &GraphBindings<'a>) -> Result<Vec<Capture<'a>>, BuildError> {
        Ok(self
            .inner
            .bind(bindings)?
            .into_iter()
            .map(Capture::from_serialized)
            .collect())
    }
}
