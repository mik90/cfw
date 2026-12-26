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
use callback_graph::{BuildError, GraphBindings, GraphPlan, capture::CapturePlan};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct CaptureOptions {
    pub capacity: usize,
    pub excluded_channels: BTreeSet<callback::ChannelName>,
}
impl CaptureOptions {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            excluded_channels: BTreeSet::new(),
        }
    }
    /// Exclude a resolved channel name, including any callback-instance override.
    pub fn exclude(mut self, channel: impl Into<callback::ChannelName>) -> Self {
        self.excluded_channels.insert(channel.into());
        self
    }
}

pub struct GraphCapturePlan(CapturePlan);
impl GraphCapturePlan {
    /// Register all callbacks first. Each discovered data channel gets one capture.
    pub fn declare(plan: &mut GraphPlan, options: &CaptureOptions) -> Result<Self, BuildError> {
        Ok(Self(plan.declare_captures(
            options.capacity,
            &options.excluded_channels,
        )?))
    }
    pub fn channels(&self) -> &[callback::ChannelName] {
        self.0.channels()
    }
    pub fn bind<'a>(self, bindings: &GraphBindings<'a>) -> Result<Vec<Capture<'a>>, BuildError> {
        Ok(self
            .0
            .bind(bindings)?
            .into_iter()
            .map(Capture::from_serialized)
            .collect())
    }
}
