//! Human-readable snapshots of callback input state.
use core::fmt;

use crate::{Callback, ChannelName, visit_readiness_snapshots};

/// The observable state of one callback input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadinessSnapshot<'a> {
    /// Position of the input in the callback's declaration order.
    pub input_index: usize,
    pub channel: &'a ChannelName,
    /// Whether this input gates the callback's scheduling readiness.
    pub required: bool,
    /// Whether this input's own trigger policy can request execution.
    pub trigger: bool,
    /// For required inputs, whether the prepared snapshot is ready. For optional
    /// inputs, whether the prepared read buffer contains a message.
    pub ready: bool,
    /// For required inputs, whether queued arrivals would satisfy the required
    /// minimum. For optional inputs, whether any messages are pending.
    pub available: bool,
    /// Messages currently in the prepared read buffer.
    pub prepared_len: usize,
    /// Messages buffered in the read and write buffers, or queued in transport.
    pub pending_len: usize,
    /// Required message count for gating inputs, or `None` for optional inputs.
    pub min_count: Option<usize>,
}

/// Displayable snapshot of a callback's input state.
pub struct CallbackReadinessSnapshot<'a> {
    callback: &'a dyn Callback,
    include_optional_inputs: bool,
    include_queue_usage: bool,
    color: bool,
    indent: usize,
}

/// Snapshot a callback's input state for diagnostics and tests.
///
/// Optional inputs and queue usage are included by default. Use
/// [`CallbackReadinessSnapshot::include_optional_inputs`] and
/// [`CallbackReadinessSnapshot::include_queue_usage`] to produce a concise report.
pub fn readiness_snapshot(callback: &dyn Callback) -> CallbackReadinessSnapshot<'_> {
    CallbackReadinessSnapshot {
        callback,
        include_optional_inputs: true,
        include_queue_usage: true,
        color: true,
        indent: 0,
    }
}

impl CallbackReadinessSnapshot<'_> {
    /// Include inputs that do not gate scheduling readiness.
    pub fn include_optional_inputs(mut self, include: bool) -> Self {
        self.include_optional_inputs = include;
        self
    }

    /// Show prepared and pending message counts instead of only yes/no state.
    pub fn include_queue_usage(mut self, include: bool) -> Self {
        self.include_queue_usage = include;
        self
    }

    /// Enable or disable ANSI colors in the snapshot.
    pub fn color(mut self, color: bool) -> Self {
        self.color = color;
        self
    }

    /// Indent every line by this many spaces when embedded in another report.
    pub fn indent(mut self, spaces: usize) -> Self {
        self.indent = spaces;
        self
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn write_spaces(f: &mut fmt::Formatter<'_>, count: usize) -> fmt::Result {
    for _ in 0..count {
        f.write_str(" ")?;
    }
    Ok(())
}

impl fmt::Display for CallbackReadinessSnapshot<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let style = crate::SnapshotStyle::new(self.color);
        write_spaces(f, self.indent)?;
        style.write_value(
            f,
            if self.callback.required_inputs_ready() {
                "ready"
            } else {
                "not ready"
            },
        )?;
        let mut wrote_input = false;
        let mut error = Ok(());
        visit_readiness_snapshots(self.callback, &mut |snapshot| {
            if error.is_err() || (!snapshot.required && !self.include_optional_inputs) {
                return;
            }
            wrote_input = true;
            let result = (|| -> fmt::Result {
                f.write_str("\n")?;
                write_spaces(f, self.indent + 2)?;
                write!(f, "[{}] channel=", snapshot.input_index)?;
                style.write_channel_name(f, snapshot.channel.as_str())?;
                f.write_str(" required=")?;
                style.write_value(f, yes_no(snapshot.required))?;
                f.write_str(" trigger=")?;
                style.write_value(f, yes_no(snapshot.trigger))?;
                if self.include_queue_usage {
                    match snapshot.min_count {
                        Some(min_count) => {
                            f.write_str(" prepared=")?;
                            style.write_value(
                                f,
                                format_args!("{}/{}", snapshot.prepared_len, min_count),
                            )?;
                        }
                        None => {
                            f.write_str(" prepared=")?;
                            style.write_value(f, snapshot.prepared_len)?;
                        }
                    }
                    f.write_str(" available=")?;
                    style.write_value(f, yes_no(snapshot.available))?;
                    f.write_str(" pending=")?;
                    style.write_value(f, snapshot.pending_len)?;
                } else {
                    f.write_str(" prepared=")?;
                    style.write_value(f, yes_no(snapshot.ready))?;
                    f.write_str(" available=")?;
                    style.write_value(f, yes_no(snapshot.available))?;
                }
                Ok(())
            })();
            if let Err(write_error) = result {
                error = Err(write_error);
            }
        });
        error?;
        if !wrote_input {
            f.write_str(if self.include_optional_inputs {
                " (no inputs)"
            } else {
                " (no required inputs)"
            })?;
        }
        Ok(())
    }
}

impl fmt::Debug for CallbackReadinessSnapshot<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CallbackNode, ChannelPlan, Context, LoanError, Required, RequiredSpanEndpoint, Subscriber,
        SubscriberPolicy, time::FrameworkTime,
    };
    use alloc::format;

    type TestInputs<'a> = (
        Required<Subscriber<'a, u32>>,
        (
            Subscriber<'a, u32>,
            RequiredSpanEndpoint<Subscriber<'a, u32>>,
        ),
    );

    fn flush_at(publisher: &mut crate::Publisher<'_, u32>, nanos: i64) {
        publisher.flush(FrameworkTime::from_nanos(nanos));
    }

    #[test]
    fn reports_required_and_optional_input_queue_state() {
        let mut numbers_plan = ChannelPlan::<u32>::new("numbers");
        let numbers_publisher_key = numbers_plan.publisher(1);
        let numbers_subscriber_key = numbers_plan.subscriber_with_policy(
            2,
            SubscriberPolicy {
                trigger: true,
                keep_across_runs: false,
            },
        );
        let mut notes_plan = ChannelPlan::<u32>::new("notes");
        let notes_publisher_key = notes_plan.publisher(1);
        let notes_subscriber_key =
            notes_plan.subscriber_with_policy(2, SubscriberPolicy::default());
        let mut span_plan = ChannelPlan::<u32>::new("span");
        let span_publisher_key = span_plan.publisher(2);
        let span_subscriber_key = span_plan.subscriber_with_policy(
            2,
            SubscriberPolicy {
                trigger: false,
                keep_across_runs: true,
            },
        );

        let numbers_storage = numbers_plan.allocate().unwrap();
        let notes_storage = notes_plan.allocate().unwrap();
        let span_storage = span_plan.allocate().unwrap();
        let numbers_bindings = numbers_storage.bind();
        let notes_bindings = notes_storage.bind();
        let span_bindings = span_storage.bind();
        let mut numbers_publisher = numbers_bindings
            .take_publisher(&numbers_publisher_key)
            .unwrap();
        let mut notes_publisher = notes_bindings.take_publisher(&notes_publisher_key).unwrap();
        let mut span_publisher = span_bindings.take_publisher(&span_publisher_key).unwrap();
        let numbers_subscriber = numbers_bindings
            .take_subscriber(&numbers_subscriber_key)
            .unwrap();
        let notes_subscriber = notes_bindings
            .take_subscriber(&notes_subscriber_key)
            .unwrap();
        let span_subscriber = span_bindings.take_subscriber(&span_subscriber_key).unwrap();

        let mut node = CallbackNode::new(
            (
                Required(numbers_subscriber),
                (
                    notes_subscriber,
                    RequiredSpanEndpoint::new(span_subscriber, 2),
                ),
            ),
            (),
            |_: &TestInputs<'_>, _: &mut (), _: &Context| -> Result<(), LoanError> { Ok(()) },
        );

        assert_eq!(
            format!("{}", readiness_snapshot(&node).color(false)),
            "not ready\n  [0] channel=\"numbers\" required=yes trigger=yes prepared=0/1 available=no pending=0\n  [1] channel=\"notes\" required=no trigger=no prepared=0 available=no pending=0\n  [2] channel=\"span\" required=yes trigger=no prepared=0/2 available=no pending=0"
        );
        assert_eq!(
            format!(
                "{}",
                readiness_snapshot(&node)
                    .color(false)
                    .include_optional_inputs(false)
                    .include_queue_usage(false)
            ),
            "not ready\n  [0] channel=\"numbers\" required=yes trigger=yes prepared=no available=no\n  [2] channel=\"span\" required=yes trigger=no prepared=no available=no"
        );

        numbers_publisher.publish(7).unwrap();
        flush_at(&mut numbers_publisher, 1);
        assert_eq!(
            format!("{}", readiness_snapshot(&node).color(false)),
            "not ready\n  [0] channel=\"numbers\" required=yes trigger=yes prepared=0/1 available=yes pending=1\n  [1] channel=\"notes\" required=no trigger=no prepared=0 available=no pending=0\n  [2] channel=\"span\" required=yes trigger=no prepared=0/2 available=no pending=0"
        );

        span_publisher.publish(1).unwrap();
        span_publisher.publish(2).unwrap();
        flush_at(&mut span_publisher, 2);
        notes_publisher.publish(9).unwrap();
        flush_at(&mut notes_publisher, 3);
        assert!(!node.required_inputs_ready());
        assert!(node.required_inputs_available());

        node.update_inputs();
        assert!(node.required_inputs_ready());
        assert_eq!(
            format!("{}", readiness_snapshot(&node).color(false)),
            "ready\n  [0] channel=\"numbers\" required=yes trigger=yes prepared=1/1 available=yes pending=1\n  [1] channel=\"notes\" required=no trigger=no prepared=1 available=yes pending=1\n  [2] channel=\"span\" required=yes trigger=no prepared=2/2 available=yes pending=2"
        );
    }

    #[test]
    fn reports_callbacks_without_inputs() {
        let node = CallbackNode::new(
            (),
            (),
            |_: &(), _: &mut (), _: &Context| -> Result<(), LoanError> { Ok(()) },
        );
        assert_eq!(
            format!("{}", readiness_snapshot(&node).color(false)),
            "ready (no inputs)"
        );
        assert_eq!(
            format!(
                "{}",
                readiness_snapshot(&node)
                    .color(false)
                    .include_optional_inputs(false)
            ),
            "ready (no required inputs)"
        );
        assert_eq!(
            format!("{}", readiness_snapshot(&node).color(false).indent(4)),
            "    ready (no inputs)"
        );
    }
}
