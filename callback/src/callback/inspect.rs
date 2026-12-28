//! Build-time callback metadata and diagnostic endpoint traversal.
use alloc::vec::Vec;

use super::{Callback, CallbackEndpointVisitor, InputEndpointView, OutputEndpointView};
use crate::channel_name::ChannelName;
use crate::execution_log_schema::{Direction, EndpointDescriptor};
use crate::readiness_snapshot::ReadinessSnapshot;

/// Static details captured for each recording endpoint.
#[derive(Clone, Copy, Debug)]
pub struct CallbackEndpointDetails {
    pub payload_type: &'static str,
    pub capacity: Option<usize>,
    pub triggers_execution: bool,
}

/// Metadata captured once when a callback is bound into a graph.
///
/// Endpoint fields come from [`Callback::visit_endpoints`].
#[derive(Clone, Debug)]
pub struct CallbackInfo {
    /// Channel names used by callback endpoints, in declaration order.
    pub channel_names: Vec<ChannelName>,
    /// Number of native required inputs that gate scheduling.
    pub required_input_slots: usize,
    /// Whether any input can request execution without a timer.
    pub has_triggering_inputs: bool,
    /// Whether all outputs are known to avoid external transport delivery.
    pub outputs_are_local: bool,
    /// Endpoint descriptors recorded for execution logging.
    pub recording_endpoints: Vec<EndpointDescriptor>,
    /// Static endpoint details matching `recording_endpoints` by index.
    pub endpoint_details: Vec<CallbackEndpointDetails>,
}

impl Default for CallbackInfo {
    fn default() -> Self {
        Self {
            channel_names: Vec::new(),
            required_input_slots: 0,
            has_triggering_inputs: false,
            outputs_are_local: true,
            recording_endpoints: Vec::new(),
            endpoint_details: Vec::new(),
        }
    }
}

impl CallbackInfo {
    /// Collect endpoint-derived metadata from a callback.
    pub fn collect(callback: &dyn Callback) -> Self {
        let mut collector = Collector {
            info: Self::default(),
            input_ordinal: 0,
            output_ordinal: 0,
        };
        callback.visit_endpoints(&mut collector);
        collector.info
    }
}

struct Collector {
    info: CallbackInfo,
    input_ordinal: usize,
    output_ordinal: usize,
}

impl CallbackEndpointVisitor for Collector {
    fn input(&mut self, input: &dyn InputEndpointView) {
        self.info.channel_names.push(input.channel_name().clone());
        self.info.required_input_slots += usize::from(input.is_required());
        self.info.has_triggering_inputs |= input.triggers_execution();
        self.info.endpoint_details.push(CallbackEndpointDetails {
            payload_type: input.payload_type(),
            capacity: input.capacity(),
            triggers_execution: input.triggers_execution(),
        });
        self.info.recording_endpoints.push(EndpointDescriptor {
            ordinal: self.input_ordinal,
            channel: input.channel_name().clone(),
            direction: Direction::Received,
            transport: input.transport(),
            kind: input.transport_kind(),
            payload_type: input.payload_type().into(),
            publisher_index: input.publisher_index(),
        });
        self.input_ordinal += 1;
    }

    fn output(&mut self, output: &dyn OutputEndpointView) {
        self.info.channel_names.push(output.channel_name().clone());
        self.info.outputs_are_local &= output.is_local();
        self.info.endpoint_details.push(CallbackEndpointDetails {
            payload_type: output.payload_type(),
            capacity: output.capacity(),
            triggers_execution: false,
        });
        self.info.recording_endpoints.push(EndpointDescriptor {
            ordinal: self.output_ordinal,
            channel: output.channel_name().clone(),
            direction: Direction::Published,
            transport: output.transport(),
            kind: output.transport_kind(),
            payload_type: output.payload_type().into(),
            publisher_index: output.publisher_index(),
        });
        self.output_ordinal += 1;
    }

    fn channel(&mut self, channel: &ChannelName) {
        self.info.channel_names.push(channel.clone());
    }
}

/// Visit each input in declaration order with its current state.
pub fn visit_readiness_snapshots(
    callback: &dyn Callback,
    visit: &mut dyn FnMut(ReadinessSnapshot<'_>),
) {
    struct Visitor<'a> {
        visit: &'a mut dyn FnMut(ReadinessSnapshot<'_>),
        next_input_index: usize,
    }
    impl CallbackEndpointVisitor for Visitor<'_> {
        fn input(&mut self, input: &dyn InputEndpointView) {
            let input_index = self.next_input_index;
            self.next_input_index += 1;
            (self.visit)(input.snapshot(input_index));
        }
        fn output(&mut self, _: &dyn OutputEndpointView) {}
        fn channel(&mut self, _: &ChannelName) {}
    }
    callback.visit_endpoints(&mut Visitor {
        visit,
        next_input_index: 0,
    });
}
