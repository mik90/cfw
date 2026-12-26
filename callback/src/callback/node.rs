use super::{Callback, endpoints::*};
use crate::{
    CallbackError, Context, LoanError,
    execution_log_schema::{Direction, EndpointDescriptor, LoggedMessage},
    readiness::CallbackReadiness,
    readiness_snapshot::ReadinessSnapshot,
    time::FrameworkTime,
    wake::{WakeHandle, gated_wake},
};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// A callback with typed endpoint collections and a statically dispatched body.
/// Collections may be individual endpoints, pairs, or structs implementing
/// [`Inputs`] and [`Outputs`]. The body can capture its user state by value.
/// Required native inputs are wrapped in [`Required`]; readiness is checked on
/// their prepared snapshots before the body constructs any input or output views.
pub struct CallbackNode<I, O, F> {
    inputs: I,
    outputs: O,
    body: F,
    required: Option<Arc<CallbackReadiness>>,
}

impl<I, O, F> CallbackNode<I, O, F> {
    pub fn new(inputs: I, outputs: O, body: F) -> Self {
        Self {
            inputs,
            outputs,
            body,
            required: None,
        }
    }
}

impl<I, O, F> Callback for CallbackNode<I, O, F>
where
    I: Inputs + Send,
    O: Outputs + Send,
    F: FnMut(&I, &mut O, &Context) -> Result<(), LoanError> + Send,
{
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        (self.body)(&self.inputs, &mut self.outputs, context)
    }
    fn update_inputs(&mut self) {
        if let Some(required) = &self.required {
            required.prepared();
        }
        self.inputs.visit_mut(&mut Update);
    }
    fn finish_inputs(&mut self) {
        self.inputs.visit_mut(&mut Finish);
    }
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        self.inputs.visit_mut(&mut Clear);
        Ok(())
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        let layout = self.required_layout();
        let required =
            (layout.slots > 0).then(|| CallbackReadiness::new(layout.slots, layout.trigger_mask));
        let mut visitor = Wake {
            wake,
            next_slot: 0,
            tracker: required.clone(),
        };
        self.inputs.visit_mut(&mut visitor);
        self.required = required;
    }
    fn required_input_slots(&self) -> usize {
        self.required_layout().slots
    }
    fn has_pending_triggering_inputs(&self) -> bool {
        let mut pending = Pending(false);
        self.inputs.visit(&mut pending);
        pending.0
    }
    fn has_triggering_inputs(&self) -> bool {
        let mut visitor = Triggers(false);
        self.inputs.visit(&mut visitor);
        visitor.0
    }
    fn required_inputs_ready(&self) -> bool {
        let mut readiness = Readiness {
            available: false,
            ready: true,
        };
        self.inputs.visit(&mut readiness);
        readiness.ready
    }
    fn required_inputs_available(&self) -> bool {
        let mut readiness = Readiness {
            available: true,
            ready: true,
        };
        self.inputs.visit(&mut readiness);
        readiness.ready
    }
    fn required_input_count(&self) -> Option<usize> {
        let mut count = RequiredCount {
            total: 0,
            found: false,
        };
        self.inputs.visit(&mut count);
        count.found.then_some(count.total)
    }
    fn visit_readiness_snapshots(&self, visit: &mut dyn FnMut(ReadinessSnapshot<'_>)) {
        let mut snapshots = ReadinessSnapshots {
            visit,
            next_input_index: 0,
        };
        self.inputs.visit(&mut snapshots);
    }
    fn flush_outputs(&mut self, timestamp: FrameworkTime) {
        self.outputs.visit_mut(&mut Flush(timestamp));
    }
    fn discard_outputs(&mut self) {
        self.outputs.visit_mut(&mut Discard);
    }
    fn outputs_are_local(&self) -> bool {
        let mut local = LocalOutputs(true);
        self.outputs.visit(&mut local);
        local.0
    }
    fn visit_channel_names(&self, visit: &mut dyn FnMut(&str)) {
        let mut names = Names(visit);
        self.inputs.visit(&mut names);
        self.outputs.visit(&mut names);
    }
    fn recording_endpoints(&self) -> Option<Vec<EndpointDescriptor>> {
        let mut descriptors = Descriptors {
            endpoints: Vec::new(),
            ordinal: 0,
        };
        self.inputs.visit(&mut descriptors);
        descriptors.ordinal = 0;
        self.outputs.visit(&mut descriptors);
        Some(descriptors.endpoints)
    }
    fn visit_prepared_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.inputs.visit(&mut Messages { visit, ordinal: 0 });
    }
    fn visit_pending_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.outputs.visit(&mut Messages { visit, ordinal: 0 });
    }
}

struct Update;
impl InputVisitorMut for Update {
    fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
        endpoint.update();
    }
}
struct Finish;
impl InputVisitorMut for Finish {
    fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
        endpoint.finish();
    }
}
struct Clear;
impl InputVisitorMut for Clear {
    fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
        endpoint.clear();
    }
}
struct Wake {
    wake: WakeHandle,
    next_slot: usize,
    tracker: Option<Arc<CallbackReadiness>>,
}
impl InputVisitorMut for Wake {
    fn visit(&mut self, endpoint: &mut impl InputEndpoint) {
        if endpoint.is_required() {
            let slot = self.next_slot;
            self.next_slot += 1;
            let tracker = self
                .tracker
                .as_ref()
                .expect("required endpoint must have a readiness tracker")
                .clone();
            endpoint.set_required_waker(self.wake.clone(), tracker, slot);
        } else if let Some(tracker) = &self.tracker {
            endpoint.set_waker(gated_wake(self.wake.clone(), tracker.clone()));
        } else {
            endpoint.set_waker(self.wake.clone());
        }
    }
}
struct RequiredLayout {
    slots: usize,
    trigger_mask: usize,
}
impl InputVisitor for RequiredLayout {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        if endpoint.is_required() {
            if endpoint.triggers_execution() {
                self.trigger_mask |= 1usize << self.slots;
            }
            self.slots += 1;
        }
    }
}
impl<I, O, F> CallbackNode<I, O, F>
where
    I: Inputs,
{
    fn required_layout(&self) -> RequiredLayout {
        let mut layout = RequiredLayout {
            slots: 0,
            trigger_mask: 0,
        };
        self.inputs.visit(&mut layout);
        layout
    }
}
struct Pending(bool);
impl InputVisitor for Pending {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        self.0 |= endpoint.requests_execution();
    }
}
struct ReadinessSnapshots<'visit> {
    visit: &'visit mut dyn FnMut(ReadinessSnapshot<'_>),
    next_input_index: usize,
}
impl InputVisitor for ReadinessSnapshots<'_> {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        let input_index = self.next_input_index;
        self.next_input_index += 1;
        (self.visit)(endpoint.input_snapshot(input_index));
    }
}
struct RequiredCount {
    total: usize,
    found: bool,
}
impl InputVisitor for RequiredCount {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        if let Some(len) = endpoint.required_pending_len() {
            self.found = true;
            self.total = self.total.saturating_add(len);
        }
    }
}
struct Readiness {
    available: bool,
    ready: bool,
}
impl InputVisitor for Readiness {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        self.ready &= if self.available {
            endpoint.required_available()
        } else {
            endpoint.required_ready()
        };
    }
}
struct Flush(FrameworkTime);
impl OutputVisitorMut for Flush {
    fn visit(&mut self, endpoint: &mut impl OutputEndpoint) {
        endpoint.flush(self.0);
    }
}
struct Discard;
impl OutputVisitorMut for Discard {
    fn visit(&mut self, endpoint: &mut impl OutputEndpoint) {
        endpoint.discard();
    }
}
struct LocalOutputs(bool);
impl OutputVisitor for LocalOutputs {
    fn visit(&mut self, endpoint: &impl OutputEndpoint) {
        self.0 &= endpoint.is_local();
    }
}
struct Triggers(bool);
impl InputVisitor for Triggers {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        self.0 |= endpoint.triggers_execution();
    }
}
struct Names<'a>(&'a mut dyn FnMut(&str));
impl InputVisitor for Names<'_> {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        (self.0)(endpoint.channel_name());
    }
}
impl OutputVisitor for Names<'_> {
    fn visit(&mut self, endpoint: &impl OutputEndpoint) {
        (self.0)(endpoint.channel_name());
    }
}
struct Descriptors {
    endpoints: Vec<EndpointDescriptor>,
    ordinal: usize,
}
impl Descriptors {
    fn push<P: Endpoint>(&mut self, endpoint: &P, direction: Direction) {
        self.endpoints.push(EndpointDescriptor {
            ordinal: self.ordinal,
            direction,
            channel: endpoint.channel_name().into(),
            transport: endpoint.transport(),
            kind: endpoint.transport_kind(),
            payload_type: core::any::type_name::<P::Payload>().into(),
            publisher_index: endpoint.publisher_index(),
        });
        self.ordinal += 1;
    }
}
impl InputVisitor for Descriptors {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        self.push(endpoint, Direction::Received);
    }
}
impl OutputVisitor for Descriptors {
    fn visit(&mut self, endpoint: &impl OutputEndpoint) {
        self.push(endpoint, Direction::Published);
    }
}
struct Messages<'a> {
    visit: &'a mut dyn FnMut(LoggedMessage),
    ordinal: usize,
}
impl InputVisitor for Messages<'_> {
    fn visit(&mut self, endpoint: &impl InputEndpoint) {
        endpoint.visit_headers(|header| {
            (self.visit)(LoggedMessage {
                ordinal: self.ordinal,
                header,
            })
        });
        self.ordinal += 1;
    }
}
impl OutputVisitor for Messages<'_> {
    fn visit(&mut self, endpoint: &impl OutputEndpoint) {
        endpoint.visit_headers(|header| {
            (self.visit)(LoggedMessage {
                ordinal: self.ordinal,
                header,
            })
        });
        self.ordinal += 1;
    }
}
#[cfg(test)]
mod tests {

    use super::*;
    use crate::{
        ChannelPlan, Publisher, Subscriber, SubscriberPolicy,
        callback::execute_callback,
        context::testing,
        string_interner::{CallbackNameInterner, ChannelNameInterner},
    };
    use googletest::prelude::*;

    #[gtest]
    fn create_manual_node() {
        let mut small_number_channel_plan = ChannelPlan::<u8>::new("small_numbers");
        let small_number_subscriber_key = small_number_channel_plan.subscriber(5);
        let small_number_publisher_key = small_number_channel_plan.publisher(1);

        let mut big_number_channel_plans = ChannelPlan::<u64>::new("big_numbers");
        let big_number_publisher_key = big_number_channel_plans.publisher(1);
        let big_number_subscriber_key = big_number_channel_plans.subscriber(1);

        let small_number_channel_storage = {
            let storage = small_number_channel_plan.allocate();
            assert_that!(storage, ok(anything()));
            storage.unwrap()
        };

        let big_number_channel_storage = {
            let storage = big_number_channel_plans.allocate();
            assert_that!(storage, ok(anything()));
            storage.unwrap()
        };

        let small_number_channel_bindings = small_number_channel_storage.bind();

        // Callback will use this
        let small_number_subscriber = {
            let subscriber =
                small_number_channel_bindings.take_subscriber(&small_number_subscriber_key);
            assert_that!(subscriber, ok(anything()));
            subscriber.unwrap()
        };

        // For injecting via test
        let mut small_number_publisher = {
            let publisher =
                small_number_channel_bindings.take_publisher(&small_number_publisher_key);
            assert_that!(publisher, ok(anything()));
            publisher.unwrap()
        };

        let big_number_channel_bindings = big_number_channel_storage.bind();

        // Callback will use this
        let big_number_publisher = {
            let publisher = big_number_channel_bindings.take_publisher(&big_number_publisher_key);
            assert_that!(publisher, ok(anything()));
            publisher.unwrap()
        };

        // For listening to callback from test.
        let big_number_subscriber = {
            let subscriber =
                big_number_channel_bindings.take_subscriber(&big_number_subscriber_key);
            assert_that!(subscriber, ok(anything()));
            subscriber.unwrap()
        };

        let required_subscriber = Required(small_number_subscriber);

        let body = |inputs: &Required<Subscriber<'_, u8>>,
                    outputs: &mut Publisher<'_, u64>,
                    _: &Context|
         -> Result<(), LoanError> {
            let number = inputs.0.input_readonly().value().copied();
            assert_that!(number, some(anything()));

            outputs.publish(u64::from(number.unwrap()))?;
            Ok(())
        };

        let mut callback_node = CallbackNode::new(required_subscriber, big_number_publisher, body);

        let now = FrameworkTime::from_nanos(42);
        small_number_publisher.publish(7).unwrap();
        small_number_publisher.flush(now);

        let ran = execute_callback(
            &mut callback_node,
            &testing::ContextBuilder::with_time(now).build(),
        )
        .unwrap();
        expect_true!(ran);

        big_number_subscriber.update();
        expect_that!(
            big_number_subscriber
                .input_forwardable()
                .pop()
                .unwrap()
                .message,
            eq(7)
        );
    }

    #[gtest]
    fn reports_recording_descriptors_for_heterogeneous_ports() {
        let mut numbers = ChannelPlan::<u32>::new("numbers");
        let number_in = numbers.subscriber(1);
        let mut labels = ChannelPlan::<String>::new("labels");
        let label_in = labels.subscriber(1);
        let mut results = ChannelPlan::<u64>::new("results");
        let result_out = results.publisher(1);
        let numbers = numbers.allocate().unwrap();
        let labels = labels.allocate().unwrap();
        let results = results.allocate().unwrap();
        let numbers = numbers.bind();
        let labels = labels.bind();
        let results = results.bind();
        let callback_inputs = (
            Required(numbers.take_subscriber(&number_in).unwrap()),
            labels.take_subscriber(&label_in).unwrap(),
        );
        let callback_outputs = results.take_publisher(&result_out).unwrap();
        let node = CallbackNode::new(
            callback_inputs,
            callback_outputs,
            |_: &(Required<Subscriber<'_, u32>>, Subscriber<'_, String>),
             _: &mut Publisher<'_, u64>,
             _: &Context|
             -> Result<(), LoanError> { Ok(()) },
        );

        let descriptors = node.recording_endpoints().unwrap();
        assert_that!(
            descriptors
                .iter()
                .map(|p| (p.channel.as_str(), p.ordinal))
                .collect::<Vec<_>>(),
            container_eq([("numbers", 0), ("labels", 1), ("results", 0)])
        );
        expect_eq!(descriptors[0].payload_type, core::any::type_name::<u32>());
        expect_eq!(
            descriptors[1].payload_type,
            core::any::type_name::<String>()
        );
        expect_eq!(descriptors[2].direction, Direction::Published);
        assert_true!(node.outputs_are_local());
    }

    #[gtest]
    fn required_inputs_become_available_before_they_are_prepared() {
        let mut numbers = ChannelPlan::<u32>::new("numbers");
        let test_number_publisher = numbers.publisher(1);
        let number_in = numbers.subscriber_with_policy(
            1,
            SubscriberPolicy {
                trigger: true,
                keep_across_runs: false,
            },
        );
        let mut labels = ChannelPlan::<String>::new("labels");
        let label_out = labels.publisher(1);
        let label_in = labels.subscriber(1);
        let numbers = numbers.allocate().unwrap();
        let labels = labels.allocate().unwrap();
        let numbers = numbers.bind();
        let labels = labels.bind();
        let mut test_number_publisher = numbers.take_publisher(&test_number_publisher).unwrap();
        let mut test_label_publisher = labels.take_publisher(&label_out).unwrap();
        let callback_inputs = (
            Required(numbers.take_subscriber(&number_in).unwrap()),
            labels.take_subscriber(&label_in).unwrap(),
        );
        let mut node = CallbackNode::new(
            callback_inputs,
            (),
            |_: &(Required<Subscriber<'_, u32>>, Subscriber<'_, String>),
             _: &mut (),
             _: &Context|
             -> Result<(), LoanError> { Ok(()) },
        );

        let now = FrameworkTime::from_nanos(10);
        test_number_publisher.publish(42).unwrap();
        test_number_publisher.flush(now);
        test_label_publisher.publish("label".into()).unwrap();
        test_label_publisher.flush(now);
        assert_true!(node.required_inputs_available());
        assert_true!(!node.required_inputs_ready());

        node.update_inputs();
        let mut records = Vec::new();
        node.visit_prepared_messages(&mut |record| records.push(record));
        assert_that!(
            records.iter().map(|r| r.ordinal).collect::<Vec<_>>(),
            container_eq([0, 1])
        );
        assert_true!(records.iter().all(|r| r.header.published_at == now));

        node.reset_inputs().unwrap();
        assert_true!(!node.required_inputs_available());
        assert_true!(!node.required_inputs_ready());
    }

    #[gtest]
    fn failed_body_discards_its_outputs_and_resets_required_inputs() {
        let mut numbers = ChannelPlan::<u32>::new("numbers");
        let test_number_publisher = numbers.publisher(1);
        let number_in = numbers.subscriber_with_policy(
            1,
            SubscriberPolicy {
                trigger: true,
                keep_across_runs: false,
            },
        );
        let mut results = ChannelPlan::<u64>::new("results");
        let result_out = results.publisher(1);
        let result_in = results.subscriber(1);
        let numbers = numbers.allocate().unwrap();
        let results = results.allocate().unwrap();
        let numbers = numbers.bind();
        let results = results.bind();
        let mut test_number_publisher = numbers.take_publisher(&test_number_publisher).unwrap();
        let result_in = results.take_subscriber(&result_in).unwrap();
        let mut fail_next = true;
        let mut node = CallbackNode::new(
            Required(numbers.take_subscriber(&number_in).unwrap()),
            results.take_publisher(&result_out).unwrap(),
            move |inputs: &Required<Subscriber<'_, u32>>,
                  output: &mut Publisher<'_, u64>,
                  _: &Context| {
                let number = inputs.0.input_readonly().value().copied().unwrap();
                output.publish(u64::from(number))?;
                if core::mem::take(&mut fail_next) {
                    return Err(LoanError::LoanCapacityReached);
                }
                Ok(())
            },
        );

        let now = FrameworkTime::from_nanos(10);
        let callback_name = alloc::sync::Arc::new(crate::CallbackName::from("numbers"));
        let names = ChannelNameInterner::new();
        let callbacks = CallbackNameInterner::new();
        let context = Context::new(
            now,
            &callback_name,
            &names,
            &callbacks,
            &crate::executor::NoopStopSignal,
        );

        test_number_publisher.publish(7).unwrap();
        test_number_publisher.flush(now);
        assert_true!(execute_callback(&mut node, &context).is_err());
        result_in.update();
        assert_true!(result_in.is_empty());
        assert_true!(!node.required_inputs_ready());
        node.visit_pending_messages(&mut |_| panic!("failed invocation retained an output"));

        test_number_publisher.publish(9).unwrap();
        test_number_publisher.flush(now);
        assert_true!(execute_callback(&mut node, &context).unwrap());
        result_in.update();
        assert_that!(result_in.input_forwardable().pop().unwrap().message, eq(9));
    }
}
