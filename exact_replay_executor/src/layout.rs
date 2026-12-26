//! Recorded endpoint layout validation shared by planning and executor setup.
use crate::ExactReplayStepError;
use callback::execution_log_schema::{Direction, EndpointDescriptor, TransportId, TransportKind};
use std::collections::HashMap;

pub(crate) struct EndpointLayout<'a> {
    pub(crate) direction: Direction,
    pub(crate) ordinal: usize,
    pub(crate) channel: &'a callback::ChannelName,
    pub(crate) payload_type: &'a str,
    pub(crate) transport: &'a TransportId,
    pub(crate) kind: TransportKind,
}
impl EndpointLayout<'_> {
    fn matches(&self, expected: &EndpointDescriptor) -> bool {
        self.channel == &expected.channel
            && self.payload_type == expected.payload_type
            && self.transport == &expected.transport
            && self.kind == expected.kind
    }
}

/// Match each recorded endpoint to an actual endpoint index after validating layout.
pub(crate) fn map_callback_endpoints(
    callback: &str,
    expected: &[EndpointDescriptor],
    actual: &[EndpointLayout<'_>],
) -> Result<Vec<usize>, ExactReplayStepError> {
    if actual.len() != expected.len() {
        return Err(ExactReplayStepError::Setup(format!(
            "endpoint count differs for '{callback}'"
        )));
    }
    let mut by_key = HashMap::with_capacity(actual.len());
    for (index, endpoint) in actual.iter().enumerate() {
        if by_key
            .insert((endpoint.direction, endpoint.ordinal), index)
            .is_some()
        {
            return Err(ExactReplayStepError::Setup(format!(
                "unknown/duplicate endpoint for '{callback}' ordinal {}",
                endpoint.ordinal
            )));
        }
    }
    let mut mapping = Vec::with_capacity(expected.len());
    for expected_endpoint in expected {
        let actual_index = by_key
            .remove(&(expected_endpoint.direction, expected_endpoint.ordinal))
            .ok_or_else(|| {
                ExactReplayStepError::Setup(format!(
                    "unknown/duplicate endpoint for '{callback}' ordinal {}",
                    expected_endpoint.ordinal
                ))
            })?;
        if !actual[actual_index].matches(expected_endpoint) {
            return Err(ExactReplayStepError::Setup(format!(
                "endpoint layout differs for '{callback}' ordinal {}",
                expected_endpoint.ordinal
            )));
        }
        mapping.push(actual_index);
    }
    Ok(mapping)
}
