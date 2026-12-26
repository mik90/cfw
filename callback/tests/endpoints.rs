use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base::arena::Arena;
use callback::message::Message;
use callback::time::FrameworkTime;
use callback::wake::{Wake, WakeHandle};
use callback::{Callback, CallbackInfo, Forwarded, LoanError, Publisher, Subscriber, TakeEntry};

struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn timestamp() -> FrameworkTime {
    FrameworkTime::from_nanos(123)
}

#[derive(Default)]
struct RecordingWake {
    wakes: AtomicUsize,
    readiness_changes: AtomicUsize,
}

impl Wake for RecordingWake {
    fn wake(&self) {
        self.wakes.fetch_add(1, Ordering::Relaxed);
    }

    fn readiness_changed(&self) {
        self.readiness_changes.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn required_inputs_wake_only_when_all_slots_become_ready() {
    use callback::{CallbackNode, Required, SubscriberPolicy};

    let policy = SubscriberPolicy {
        trigger: true,
        keep_across_runs: false,
    };
    let first_arena = Arena::new(2);
    let second_arena = Arena::new(2);
    let first = Subscriber::with_policy(2, policy);
    let second = Subscriber::with_policy(2, policy);
    let mut first_publisher = Publisher::new(first_arena.allocator(), 2);
    let mut second_publisher = Publisher::new(second_arena.allocator(), 2);
    first_publisher.connect(&first);
    second_publisher.connect(&second);

    let mut node = CallbackNode::new(
        (Required(first), Required(second)),
        (),
        |_: &(Required<Subscriber<'_, u32>>, Required<Subscriber<'_, u32>>),
         _: &mut (),
         _: &callback::Context|
         -> Result<(), LoanError> { Ok(()) },
    );
    assert_eq!(CallbackInfo::collect(&node).required_input_slots, 2);
    let wake = Arc::new(RecordingWake::default());
    let wake_handle: WakeHandle = wake.clone();
    node.set_waker(wake_handle);

    first_publisher.publish(1).unwrap();
    first_publisher.flush(timestamp());
    assert_eq!(wake.wakes.load(Ordering::Relaxed), 0);
    second_publisher.publish(2).unwrap();
    second_publisher.flush(timestamp());
    assert_eq!(wake.wakes.load(Ordering::Relaxed), 1);

    node.update_inputs();
    node.finish_inputs();
    assert!(!node.required_inputs_ready());
    first_publisher.publish(3).unwrap();
    first_publisher.flush(timestamp());
    assert_eq!(wake.wakes.load(Ordering::Relaxed), 1);
    second_publisher.publish(4).unwrap();
    second_publisher.flush(timestamp());
    assert_eq!(wake.wakes.load(Ordering::Relaxed), 2);
    assert_eq!(wake.readiness_changes.load(Ordering::Relaxed), 0);
}

#[test]
fn retained_required_messages_keep_their_slot_ready() {
    use callback::{CallbackNode, Required, SubscriberPolicy};

    let policy = SubscriberPolicy {
        trigger: true,
        keep_across_runs: false,
    };
    let first_arena = Arena::new(4);
    let second_arena = Arena::new(4);
    let first = Subscriber::with_policy(4, policy);
    let second = Subscriber::with_policy(4, policy);
    let mut first_publisher = Publisher::new(first_arena.allocator(), 4);
    let mut second_publisher = Publisher::new(second_arena.allocator(), 4);
    first_publisher.connect(&first);
    second_publisher.connect(&second);

    let mut node = CallbackNode::new(
        (Required(first), Required(second)),
        (),
        |_: &(Required<Subscriber<'_, u32>>, Required<Subscriber<'_, u32>>),
         _: &mut (),
         _: &callback::Context|
         -> Result<(), LoanError> { Ok(()) },
    );
    let wake = Arc::new(RecordingWake::default());
    let wake_handle: WakeHandle = wake.clone();
    node.set_waker(wake_handle);

    first_publisher.publish(1).unwrap();
    first_publisher.publish(2).unwrap();
    first_publisher.flush(timestamp());
    second_publisher.publish(3).unwrap();
    second_publisher.flush(timestamp());
    assert_eq!(wake.wakes.load(Ordering::Relaxed), 1);

    node.update_inputs();
    node.finish_inputs();
    second_publisher.publish(4).unwrap();
    second_publisher.flush(timestamp());
    assert_eq!(wake.wakes.load(Ordering::Relaxed), 2);
}

#[test]
fn pending_trigger_requests_ignore_retained_inputs_but_keep_unconsumed_inputs() {
    use callback::SubscriberPolicy;

    let arena = Arena::new(4);
    let retained = Subscriber::with_policy(
        4,
        SubscriberPolicy {
            trigger: true,
            keep_across_runs: true,
        },
    );
    let mut publisher = Publisher::new(arena.allocator(), 4);
    publisher.connect(&retained);
    publisher.publish(1).unwrap();
    publisher.flush(timestamp());
    assert!(retained.requests_execution());
    retained.update();
    assert!(!retained.requests_execution());
    retained.finish_iteration();
    assert!(!retained.requests_execution());
    publisher.publish(2).unwrap();
    publisher.flush(timestamp());
    assert!(retained.requests_execution());

    let arena = Arena::new(4);
    let required = Subscriber::with_policy(
        4,
        SubscriberPolicy {
            trigger: true,
            keep_across_runs: false,
        },
    );
    let mut publisher = Publisher::new(arena.allocator(), 4);
    publisher.connect(&required);
    publisher.publish(1).unwrap();
    publisher.publish(2).unwrap();
    publisher.flush(timestamp());
    required.update();
    assert!(required.requests_execution());
    required.finish_required_iteration();
    assert!(required.requests_execution());
    required.update();
    required.finish_required_iteration();
    assert!(!required.requests_execution());
}

#[test]
fn required_inputs_consume_one_message_per_run_unless_cleared() {
    use callback::{
        CallbackNameInterner, ChannelNameInterner, Context, SubscriberPolicy, execute_callback,
    };
    use callback::{CallbackNode, Required};

    fn drain_lengths(clear: bool) -> Vec<usize> {
        let arena = Arena::new(8);
        let subscriber = Subscriber::with_policy(
            8,
            SubscriberPolicy {
                trigger: true,
                keep_across_runs: false,
            },
        );
        let mut publisher = Publisher::new(arena.allocator(), 8);
        publisher.connect(&subscriber);
        for value in 0..3 {
            publisher.publish(value).unwrap();
        }
        publisher.flush(timestamp());

        let mut observed = Vec::new();
        {
            let mut node = CallbackNode::new(
                Required(subscriber),
                (),
                |input: &Required<Subscriber<'_, u32>>,
                 _: &mut (),
                 _: &Context|
                 -> Result<(), LoanError> {
                    observed.push(input.0.pending_len());
                    if clear {
                        input.0.input_readonly().clear();
                    }
                    Ok(())
                },
            );
            let callback_name = Arc::new(callback::CallbackName::from("drain"));
            let channel_names = ChannelNameInterner::new();
            let mut callback_names = CallbackNameInterner::new();
            let callback_id = callback_names.intern(callback_name.as_str());
            let context = Context::new(
                timestamp(),
                &callback_name,
                callback_id,
                &channel_names,
                &callback_names,
                &callback::executor::NoopStopSignal,
            );
            while execute_callback(&mut node, &context).unwrap() {}
        }
        observed
    }

    // The framework consumes one exposed message per run, leaving the rest.
    assert_eq!(drain_lengths(false), [3, 2, 1]);
    // Explicit consumption does not cause a second message to be discarded.
    assert_eq!(drain_lengths(true), [3, 2, 1]);
}

#[test]
fn optional_input_consumes_one_message_per_run_unless_span() {
    use callback::{
        CallbackNameInterner, CallbackNode, ChannelNameInterner, Context, Optional,
        SubscriberPolicy, execute_callback,
    };

    fn values(optional_input: bool) -> Vec<(u32, bool)> {
        let arena = Arena::new(8);
        let subscriber = Subscriber::with_policy(
            8,
            SubscriberPolicy {
                trigger: true,
                keep_across_runs: false,
            },
        );
        let mut publisher = Publisher::new(arena.allocator(), 8);
        publisher.connect(&subscriber);
        for value in 1..=3 {
            publisher.publish(value).unwrap();
        }
        publisher.flush(timestamp());

        let mut observed = Vec::new();
        {
            let callback_name = Arc::new(callback::CallbackName::from("optional"));
            let channel_names = ChannelNameInterner::new();
            let mut callback_names = CallbackNameInterner::new();
            let callback_id = callback_names.intern(callback_name.as_str());
            let context = Context::new(
                timestamp(),
                &callback_name,
                callback_id,
                &channel_names,
                &callback_names,
                &callback::executor::NoopStopSignal,
            );
            let mut node: Box<dyn Callback + '_> = if optional_input {
                Box::new(CallbackNode::new(
                    Optional(subscriber),
                    (),
                    |input: &Optional<Subscriber<'_, u32>>,
                     _: &mut (),
                     _: &Context|
                     -> Result<(), LoanError> {
                        let value = *input.0.input_readonly().value().unwrap();
                        observed.push((value, input.0.pending_len() > 1));
                        Ok(())
                    },
                ))
            } else {
                Box::new(CallbackNode::new(
                    subscriber,
                    (),
                    |input: &Subscriber<'_, u32>,
                     _: &mut (),
                     _: &Context|
                     -> Result<(), LoanError> {
                        let value = *input.input_readonly().value().unwrap();
                        observed.push((value, input.pending_len() > 1));
                        Ok(())
                    },
                ))
            };
            while execute_callback(node.as_mut(), &context).unwrap() {
                if !node.has_pending_triggering_inputs() {
                    break;
                }
            }
        }
        observed
    }

    assert_eq!(values(true), [(1, true), (2, true), (3, false)]);
    assert_eq!(values(false), [(1, true)]);
}

#[test]
fn required_span_waits_for_min_count_and_clears_the_batch() {
    use callback::{
        Callback, CallbackNameInterner, CallbackNode, ChannelNameInterner, Context, InputEndpoint,
        RequiredSpanEndpoint, SubscriberPolicy, execute_callback,
    };
    let arena = Arena::new(8);
    let subscriber = Subscriber::with_policy(
        8,
        SubscriberPolicy {
            trigger: true,
            keep_across_runs: false,
        },
    );
    let mut publisher = Publisher::new(arena.allocator(), 8);
    publisher.connect(&subscriber);
    let mut endpoint = RequiredSpanEndpoint::new(subscriber, 2);
    assert!(!endpoint.required_available());
    publisher.publish(10).unwrap();
    publisher.flush(timestamp());
    assert!(!endpoint.required_available());
    endpoint.update();
    assert!(!endpoint.required_ready());
    assert!(!endpoint.required_available());
    publisher.publish(20).unwrap();
    publisher.flush(FrameworkTime::from_nanos(124));
    assert!(endpoint.required_available());
    endpoint.update();
    assert!(endpoint.required_ready());

    let mut observed = Vec::new();
    let mut node = CallbackNode::new(
        endpoint,
        (),
        |input: &RequiredSpanEndpoint<Subscriber<'_, u32>>,
         _: &mut (),
         _: &Context|
         -> Result<(), LoanError> {
            observed.push(
                input
                    .subscriber()
                    .input_readonly()
                    .inputs()
                    .map(|message| message.message)
                    .collect::<Vec<_>>(),
            );
            Ok(())
        },
    );
    let callback_name = Arc::new(callback::CallbackName::from("span"));
    let channel_names = ChannelNameInterner::new();
    let mut callback_names = CallbackNameInterner::new();
    let callback_id = callback_names.intern(callback_name.as_str());
    let context = Context::new(
        FrameworkTime::from_nanos(125),
        &callback_name,
        callback_id,
        &channel_names,
        &callback_names,
        &callback::executor::NoopStopSignal,
    );
    assert!(execute_callback(&mut node, &context).unwrap());
    assert!(!node.required_inputs_ready());
    assert!(!node.required_inputs_available());
    assert!(!execute_callback(&mut node, &context).unwrap());
    drop(node);
    assert_eq!(observed, [vec![10, 20]]);
}

#[test]
fn required_span_visits_all_prepared_headers() {
    use callback::{InputEndpoint, RequiredSpanEndpoint, SubscriberPolicy};
    let arena = Arena::new(4);
    let subscriber = Subscriber::with_policy(
        4,
        SubscriberPolicy {
            trigger: true,
            keep_across_runs: true,
        },
    );
    let mut publisher = Publisher::new(arena.allocator(), 4);
    publisher.connect(&subscriber);
    let mut endpoint = RequiredSpanEndpoint::new(subscriber, 2);
    publisher.publish(1).unwrap();
    publisher.flush(FrameworkTime::from_nanos(1));
    publisher.publish(2).unwrap();
    publisher.flush(FrameworkTime::from_nanos(2));
    endpoint.update();
    let mut published_at = Vec::new();
    endpoint.visit_headers(|header| published_at.push(header.published_at.to_nanoseconds()));
    assert_eq!(published_at, [1, 2]);
}

#[test]
fn header_injection_preserves_identity_without_flushing_an_existing_batch() {
    use callback::message::MessageHeader;
    let arena = Arena::new(4);
    let subscriber = Subscriber::new(4);
    let mut publisher = Publisher::new(arena.allocator(), 2);
    publisher.set_publisher_index(7);
    publisher.connect(&subscriber);
    let header = MessageHeader {
        published_at: timestamp(),
        publisher_index: 9,
        batch_index: 3,
    };
    publisher.publish(10).unwrap();
    assert!(publisher.publish_with_header(header, 99).is_err());
    subscriber.update();
    assert!(subscriber.input_forwardable().is_empty());
    publisher.flush(timestamp());
    subscriber.update();
    let ordinary = subscriber.input_forwardable().pop().unwrap();
    assert_eq!(ordinary.message, 10);
    assert_eq!(
        ordinary.header,
        MessageHeader {
            published_at: timestamp(),
            publisher_index: 7,
            batch_index: 0
        }
    );
    publisher.publish_with_header(header, 42).unwrap();
    subscriber.update();
    let injected = subscriber.input_forwardable().pop().unwrap();
    assert_eq!(injected.message, 42);
    assert_eq!(injected.header, header);
    // Cancelling a pending batch leaves the next ordinary batch starting at zero.
    publisher.publish(100).unwrap();
    publisher.discard_pending();
    publisher.publish(11).unwrap();
    publisher.flush(FrameworkTime::from_nanos(124));
    subscriber.update();
    assert_eq!(
        subscriber
            .input_forwardable()
            .pop()
            .unwrap()
            .header
            .batch_index,
        0
    );
}

#[test]
fn span_inspection_retains_headers_and_payloads_until_consumed_or_evicted() {
    struct Value(u64, Counted);
    let drops = Arc::new(AtomicUsize::new(0));
    let arena = Arena::new(4);
    {
        let subscriber = Subscriber::new(2);
        let mut publisher = Publisher::new(arena.allocator(), 2);
        publisher.connect(&subscriber);
        for value in 0..2 {
            publisher
                .publish(Value(value, Counted(drops.clone())))
                .unwrap();
        }
        publisher.flush(timestamp());
        subscriber.update();
        for _ in 0..2 {
            let input = subscriber.input_forwardable();
            assert_eq!(input.len(), 2);
            assert!(!input.is_empty());
            assert_eq!(
                input.inputs().map(|m| m.message.0).collect::<Vec<_>>(),
                [0, 1]
            );
            assert!(input.inputs().all(|m| m.header.published_at == timestamp()));
            assert_eq!(
                input
                    .inputs()
                    .rev()
                    .map(|m| m.message.0)
                    .collect::<Vec<_>>(),
                [1, 0]
            );
        }
        subscriber.finish_iteration();
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        publisher.publish(Value(2, Counted(drops.clone()))).unwrap();
        publisher.flush(FrameworkTime::from_nanos(456));
        subscriber.update();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(subscriber.reader_drops(), 1);
        let mut input = subscriber.input_forwardable();
        assert_eq!(
            input.inputs().map(|m| m.message.0).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(input.pop().unwrap().message.0, 1);
        assert_eq!(
            input
                .inputs()
                .next()
                .unwrap()
                .header
                .published_at
                .to_nanoseconds(),
            456
        );
        assert_eq!(input.drain().count(), 1);
        assert!(input.is_empty());
    }
    assert_eq!(drops.load(Ordering::Relaxed), 3);
}

#[test]
fn retained_fanout_messages_outlive_endpoints() {
    let drops = Arc::new(AtomicUsize::new(0));
    let arena = Arena::new(1);
    let first = Subscriber::new(1);
    let second = Subscriber::new(1);
    let mut publisher = Publisher::new(arena.allocator(), 1);
    publisher.connect(&first);
    publisher.connect(&second);
    publisher.publish(Counted(drops.clone())).unwrap();
    assert!(first.input_forwardable().pop().is_none());
    publisher.flush(timestamp());
    drop(publisher);

    first.update();
    second.update();
    let message = first.input_forwardable().pop().unwrap();
    assert_eq!(message.header.published_at, timestamp());
    drop(first);
    drop(second);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    assert!(arena.try_allocate_uninit().is_none());
    drop(message);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(arena.try_allocate_uninit().is_some());
}

#[test]
fn loans_are_exclusive_and_cancelled_outputs_release_capacity() {
    let drops = Arc::new(AtomicUsize::new(0));
    let arena = Arena::new(1);
    let mut publisher = Publisher::new(arena.allocator(), 1);
    drop(publisher.loan_uninit().unwrap());
    let output = publisher.loan(Counted(drops.clone())).unwrap();
    assert!(arena.try_allocate_uninit().is_none());
    drop(output);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    publisher.publish(Counted(drops.clone())).unwrap();
    assert!(matches!(
        publisher.loan_uninit(),
        Err(LoanError::LoanCapacityReached)
    ));
    drop(publisher);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    assert!(arena.try_allocate_uninit().is_some());
}

#[test]
fn span_entries_share_quota_and_publish_in_send_order() {
    let arena = Arena::new(4);
    let subscriber = Subscriber::new(4);
    let mut publisher = Publisher::new(arena.allocator(), 4);
    publisher.connect(&subscriber);
    publisher.publish(10).unwrap();
    {
        let span = publisher.span();
        let first = span.take_entry_uninit().unwrap();
        let second = span.take_entry_uninit().unwrap();
        let cancelled = span.take_entry(99).unwrap();
        assert!(span.take_entry_uninit().is_none());
        assert!(matches!(span.try_take_entry_uninit(), TakeEntry::Full));
        drop(cancelled);
        let mut third = span.take_entry_uninit().unwrap();
        third.payload_uninit().write(30);
        // SAFETY: The entire u64 payload was initialized above.
        let third = unsafe { third.assume_init() };
        let mut first = first.write(1);
        let second = second.write(20);
        *first += *second;
        third.send();
        first.send();
        second.send();
        assert!(span.take_entry_uninit().is_none());
    }
    assert!(subscriber.input_forwardable().is_empty());
    publisher.flush(timestamp());
    subscriber.update();
    assert_eq!(
        subscriber
            .input_forwardable()
            .inputs()
            .map(|m| m.message)
            .collect::<Vec<_>>(),
        [10, 30, 21, 20]
    );
    assert!(
        subscriber
            .input_forwardable()
            .inputs()
            .all(|m| m.header.published_at == timestamp())
    );
    assert_eq!(
        subscriber
            .input_forwardable()
            .inputs()
            .map(|m| (m.header.publisher_index, m.header.batch_index))
            .collect::<Vec<_>>(),
        [(0, 0), (0, 1), (0, 2), (0, 3)]
    );
    subscriber.clear();
    publisher.span().take_entry(40).unwrap().send();
    publisher.discard_pending();
    assert!(arena.try_allocate_uninit().is_some());
}

#[test]
fn span_arena_exhaustion_and_unwind_release_unsent_and_cancel_sent_outputs() {
    let drops = Arc::new(AtomicUsize::new(0));
    let arena = Arena::new(2);
    let mut publisher = Publisher::new(arena.allocator(), 3);
    {
        let span = publisher.span();
        let first = span.take_entry_uninit().unwrap();
        let second = span.take_entry(Counted(drops.clone())).unwrap();
        assert!(matches!(
            span.try_take_entry_uninit(),
            TakeEntry::ArenaExhausted
        ));
        let panic =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| span.take_entry_uninit()));
        assert!(panic.is_err());
        drop(first);
        drop(span.take_entry_uninit().unwrap());
        second.send();
    }
    publisher.discard_pending();
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let span = publisher.span();
        let _unsent = span.take_entry(Counted(drops.clone())).unwrap();
        span.take_entry(Counted(drops.clone())).unwrap().send();
        panic!("callback initialization failed");
    }));
    assert!(failure.is_err());
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    publisher.discard_pending();
    assert_eq!(drops.load(Ordering::Relaxed), 3);
    let span = publisher.span();
    let _first = span.take_entry_uninit().unwrap();
    let _second = span.take_entry_uninit().unwrap();
}

#[test]
fn initialization_panic_releases_reservation_and_publisher_borrow() {
    let arena = Arena::<Message<u64>>::new(1);
    let subscriber = Subscriber::new(1);
    let mut publisher = Publisher::new(arena.allocator(), 1);
    publisher.connect(&subscriber);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut loan = publisher.loan_uninit().unwrap();
        loan.payload_uninit().write(7);
        panic!("initialization failed");
    }));
    assert!(result.is_err());
    let mut output = publisher.loan(20).unwrap();
    *output += 22;
    output.send();
    publisher.flush(timestamp());
    subscriber.update();
    assert_eq!(subscriber.input_forwardable().pop().unwrap().message, 42);
}

#[test]
fn forwarded_messages_retain_source_storage_through_destination() {
    let source_drops = Arc::new(AtomicUsize::new(0));
    let destination_drops = Arc::new(AtomicUsize::new(0));
    // Source storage outlives destination storage containing borrowed sources.
    let source_arena = Arena::new(1);
    let destination_arena = Arena::new(1);
    let source_subscriber = Subscriber::new(1);
    let destination_subscriber = Subscriber::new(1);
    let mut source = Publisher::new(source_arena.allocator(), 1);
    let mut destination = Publisher::new(destination_arena.allocator(), 1);
    source.connect(&source_subscriber);
    destination.connect(&destination_subscriber);

    source.publish(Counted(source_drops.clone())).unwrap();
    source.flush(timestamp());
    source_subscriber.update();
    let forwarded = source_subscriber.input_forwardable().pop().unwrap();
    destination
        .publish(Forwarded::new(
            Counted(destination_drops.clone()),
            forwarded,
        ))
        .unwrap();
    destination.flush(timestamp());
    drop(source);
    drop(destination);
    drop(source_subscriber);
    destination_subscriber.update();
    let retained = destination_subscriber.input_forwardable().pop().unwrap();
    drop(destination_subscriber);
    assert_eq!(
        retained.message.forwarded_messages.header.published_at,
        timestamp()
    );
    assert!(source_arena.try_allocate_uninit().is_none());
    assert!(destination_arena.try_allocate_uninit().is_none());
    drop(retained);
    assert_eq!(source_drops.load(Ordering::Relaxed), 1);
    assert_eq!(destination_drops.load(Ordering::Relaxed), 1);
    assert!(source_arena.try_allocate_uninit().is_some());
    assert!(destination_arena.try_allocate_uninit().is_some());
}

#[test]
fn worker_allocates_while_main_thread_consumes_and_requests_stop() {
    let arena = Arena::new(2);
    let subscriber = Subscriber::new(1);
    let mut publisher = Publisher::new(arena.allocator(), 1);
    publisher.connect(&subscriber);
    let (published, publications) = std::sync::mpsc::channel();
    let (control, controls) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut next = 0_u64;
            while controls.recv().unwrap() {
                publisher.publish(next).unwrap();
                publisher.flush(timestamp());
                published.send(()).unwrap();
                next += 1;
            }
        });
        for expected in 0..32 {
            control.send(true).unwrap();
            publications.recv().unwrap();
            subscriber.update();
            let message = subscriber.input_forwardable().pop().unwrap();
            assert_eq!(message.message, expected);
            // Allocation on the main thread can coexist with worker allocation.
            let spare = arena.allocate_uninit();
            assert!(arena.try_allocate_uninit().is_none());
            drop((spare, message));
        }
        // Models the control loop receiving an application shutdown signal.
        control.send(false).unwrap();
    });
    drop(subscriber);
    let first = arena.allocate_uninit();
    let second = arena.allocate_uninit();
    assert!(arena.try_allocate_uninit().is_none());
    drop((first, second));
}

#[test]
fn worker_panic_leaves_published_messages_valid_and_releases_pending_loans() {
    let drops = Arc::new(AtomicUsize::new(0));
    let arena = Arena::new(2);
    let subscriber = Subscriber::new(1);
    let mut publisher = Publisher::new(arena.allocator(), 1);
    publisher.connect(&subscriber);
    std::thread::scope(|scope| {
        let drops = drops.clone();
        let worker = scope.spawn(move || {
            publisher.publish(Counted(drops.clone())).unwrap();
            publisher.flush(timestamp());
            publisher.publish(Counted(drops)).unwrap();
            panic!("worker failed with a pending loan");
        });
        assert!(worker.join().is_err());
    });
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    subscriber.update();
    let retained = subscriber.input_forwardable().pop().unwrap();
    assert_eq!(retained.header.published_at, timestamp());
    drop(subscriber);
    drop(retained);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}
