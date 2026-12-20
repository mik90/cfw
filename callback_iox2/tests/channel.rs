use callback::InputEndpoint;
use callback::StorageError;
use callback::TakeEntry;
use callback::time::FrameworkTime;
use callback_iox2::{
    Iox2ChannelConfig, Iox2ChannelPlan, Iox2LoanError, Iox2Notification, Iox2NotifyOutput,
    Iox2OptionalInput, Iox2Required, Iox2RequiredInput, Iox2RequiredSpan, Iox2RequiredSpanInput,
    Iox2Runtime, Iox2SpanInput,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn name() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "cfw_callback_ipc_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn keep_across_runs_controls_the_iox2_read_buffer() {
    let runtime = Iox2Runtime::new().unwrap();
    for keep in [true, false] {
        let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
        let publisher_key = plan.publisher(2);
        let subscriber_key = plan.subscriber_with_keep(2, keep);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
        let mut subscriber = bindings.take_subscriber(&subscriber_key).unwrap();

        publisher.loan(1).unwrap().send();
        publisher.loan(2).unwrap().send();
        publisher.flush(FrameworkTime::from_nanos(1));
        subscriber.update();
        assert_eq!(Iox2SpanInput::new(&subscriber).len(), 2);

        InputEndpoint::finish(&mut subscriber);
        assert_eq!(
            Iox2SpanInput::new(&subscriber).len(),
            if keep { 2 } else { 0 }
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn iox2_span_input_exposes_front_value_and_pops() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let publisher_key = plan.publisher(2);
    let subscriber_key = plan.subscriber_with_keep(4, false);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    publisher.loan(10).unwrap().send();
    publisher.loan(20).unwrap().send();
    publisher.flush(FrameworkTime::from_nanos(5));
    subscriber.update();
    let mut view = Iox2SpanInput::new(&subscriber);
    assert_eq!(view.len(), 2);
    assert_eq!(view.value(), Some(&10));
    assert_eq!(
        view.header().unwrap().published_at,
        FrameworkTime::from_nanos(5)
    );
    assert_eq!(
        view.inputs()
            .map(|message| message.message)
            .collect::<Vec<_>>(),
        [10, 20]
    );
    assert!(view.pop());
    assert_eq!(view.value(), Some(&20));
    view.clear();
    assert!(view.is_empty());
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_span_waits_for_min_count_and_clears_batch() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let publisher_key = plan.publisher(2);
    let subscriber_key = plan.subscriber_with_keep(4, false);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    let mut required = Iox2RequiredSpan::new(subscriber, 2);
    assert!(!InputEndpoint::required_available(&required));
    assert!(!InputEndpoint::required_ready(&required));

    publisher.loan(1).unwrap().send();
    publisher.flush(FrameworkTime::from_nanos(1));
    assert!(!InputEndpoint::required_available(&required));
    assert!(!InputEndpoint::required_ready(&required));

    publisher.loan(2).unwrap().send();
    publisher.flush(FrameworkTime::from_nanos(2));
    assert!(InputEndpoint::required_available(&required));
    assert!(InputEndpoint::required_ready(&required));
    assert_eq!(InputEndpoint::required_pending_len(&required), Some(2));

    let mut headers = Vec::new();
    InputEndpoint::visit_headers(&required, |header| headers.push(header));
    assert_eq!(
        headers,
        [
            callback::message::MessageHeader::new(FrameworkTime::from_nanos(1)),
            callback::message::MessageHeader::new(FrameworkTime::from_nanos(2)),
        ]
    );
    {
        let view = Iox2RequiredSpanInput::new(required.subscriber(), required.min_count());
        assert_eq!(view.min_count(), 2);
        assert_eq!(view.len(), 2);
        assert_eq!(view.value(), Some(&1));
        assert_eq!(
            view.header().unwrap().published_at,
            FrameworkTime::from_nanos(1)
        );
        assert_eq!(
            view.inputs()
                .map(|message| message.message)
                .collect::<Vec<_>>(),
            [1, 2]
        );
    }
    InputEndpoint::finish(&mut required);
    assert!(!InputEndpoint::required_ready(&required));
    assert!(!InputEndpoint::required_available(&required));
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn iox2_output_span_publishes_send_order_and_enforces_capacity() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let publisher_key = plan.publisher(2);
    let subscriber_key = plan.subscriber(4);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();

    let span = publisher.span();
    let first = span.take_entry(10).unwrap();
    let second = span.take_entry(20).unwrap();
    assert!(matches!(span.try_take_entry(30), TakeEntry::Full));
    second.send();
    drop(first);
    let third = span.take_entry_uninit().unwrap();
    let mut third = third;
    third.payload_uninit().write(40);
    // SAFETY: the payload was initialized immediately above.
    let third = unsafe { third.assume_init() };
    assert_eq!(*third, 40);
    third.send();
    assert!(matches!(span.try_take_entry(50), TakeEntry::Full));

    publisher.flush(FrameworkTime::from_nanos(5));
    subscriber.update();
    let view = Iox2SpanInput::new(&subscriber);
    assert_eq!(
        view.inputs()
            .map(|message| message.message)
            .collect::<Vec<_>>(),
        [20, 40]
    );
    assert_eq!(
        view.header().unwrap().published_at,
        FrameworkTime::from_nanos(5)
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn iox2_output_span_dropped_entry_releases_quota() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let publisher_key = plan.publisher(1);
    let subscriber_key = plan.subscriber(2);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    let span = publisher.span();
    let first = span.take_entry(1).unwrap();
    assert!(matches!(span.try_take_entry(2), TakeEntry::Full));
    drop(first);
    let replacement = span.take_entry(3).unwrap();
    replacement.send();
    assert!(matches!(span.try_take_entry(4), TakeEntry::Full));
    publisher.flush(FrameworkTime::from_nanos(1));
    subscriber.update();
    assert_eq!(
        Iox2SpanInput::new(&subscriber)
            .inputs()
            .map(|message| message.message)
            .collect::<Vec<_>>(),
        [3]
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_span_retains_batch_when_keep_across_runs() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let publisher_key = plan.publisher(1);
    let subscriber_key = plan.subscriber_with_keep(2, true);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    let mut required = Iox2RequiredSpan::new(subscriber, 1);
    publisher.loan(7).unwrap().send();
    publisher.flush(FrameworkTime::from_nanos(4));
    assert!(InputEndpoint::required_available(&required));
    assert!(InputEndpoint::required_ready(&required));
    InputEndpoint::finish(&mut required);
    assert!(InputEndpoint::required_ready(&required));
    assert_eq!(required.subscriber().reader_len(), 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_span_replay_injection_reaches_min_count() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let subscriber_key = plan.subscriber_with_keep(4, true);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut replay = bindings.replay_input(&subscriber_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    let required = Iox2RequiredSpan::new(subscriber, 2);
    replay
        .inject(
            callback::message::MessageHeader::new(FrameworkTime::from_nanos(6)),
            41,
        )
        .unwrap();
    replay
        .inject(
            callback::message::MessageHeader::new(FrameworkTime::from_nanos(7)),
            42,
        )
        .unwrap();
    assert!(!InputEndpoint::required_ready(&required));
    assert!(InputEndpoint::required_available(&required));
    assert!(InputEndpoint::required_ready(&required));
    let view = Iox2RequiredSpanInput::new(required.subscriber(), required.min_count());
    assert_eq!(
        view.inputs()
            .map(|message| message.message)
            .collect::<Vec<_>>(),
        [41, 42]
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_input_waits_consumes_one_and_tracks_clear() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let publisher_key = plan.publisher(2);
    let subscriber_key = plan.subscriber_with_keep(4, false);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    let mut required = Iox2Required(subscriber);
    assert!(!InputEndpoint::required_available(&required));
    assert!(!InputEndpoint::required_ready(&required));
    assert_eq!(InputEndpoint::required_pending_len(&required), Some(0));

    publisher.loan(1).unwrap().send();
    publisher.loan(2).unwrap().send();
    publisher.flush(FrameworkTime::from_nanos(3));
    assert!(InputEndpoint::required_available(&required));
    assert!(!InputEndpoint::required_ready(&required));

    InputEndpoint::update(&mut required);
    assert!(InputEndpoint::required_ready(&required));
    assert_eq!(InputEndpoint::required_pending_len(&required), Some(2));
    let mut headers = Vec::new();
    InputEndpoint::visit_headers(&required, |header| headers.push(header));
    assert_eq!(
        headers,
        [callback::message::MessageHeader::new(
            FrameworkTime::from_nanos(3)
        )]
    );
    {
        let view = Iox2RequiredInput::new(&required.0);
        assert_eq!(*view, 1);
        assert_eq!(view.header().published_at, FrameworkTime::from_nanos(3));
    }
    InputEndpoint::finish(&mut required);
    assert_eq!(Iox2OptionalInput::new(&required.0).len(), 1);
    InputEndpoint::update(&mut required);
    {
        let mut view = Iox2RequiredInput::new(&required.0);
        assert_eq!(*view, 2);
        view.clear();
    }
    InputEndpoint::finish(&mut required);
    assert!(Iox2OptionalInput::new(&required.0).is_empty());
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_replay_injection_satisfies_readiness() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let subscriber_key = plan.subscriber_with_keep(2, true);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut replay = bindings.replay_input(&subscriber_key).unwrap();
    let subscriber = bindings.take_subscriber(&subscriber_key).unwrap();
    let mut required = Iox2Required(subscriber);
    let header = callback::message::MessageHeader::new(FrameworkTime::from_nanos(9));
    replay.inject(header, 42).unwrap();
    assert!(InputEndpoint::required_available(&required));
    assert!(!InputEndpoint::required_ready(&required));
    InputEndpoint::update(&mut required);
    assert!(InputEndpoint::required_ready(&required));
    let view = Iox2RequiredInput::new(&required.0);
    assert_eq!(*view, 42);
    assert_eq!(*view.header(), header);
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn unsent_and_cancelled_loans_release_capacity_and_success_stamps_headers() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let pub_key = plan.publisher(1);
    let sub_key = plan.subscriber(2);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut publisher = bindings.take_publisher(&pub_key).unwrap();
    let subscriber = bindings.take_subscriber(&sub_key).unwrap();
    drop(bindings);
    drop(storage); // Endpoints retain the node and service resources independently.
    drop(runtime);
    drop(publisher.loan(1).unwrap());
    publisher.loan(2).unwrap().send();
    assert!(matches!(
        publisher.loan(3),
        Err(Iox2LoanError::LoanCapacityReached)
    ));
    publisher.discard_pending();
    let stamp = FrameworkTime::from_nanos(77);
    publisher.loan(42).unwrap().send();
    publisher.flush(stamp);
    subscriber.update();
    let input = Iox2OptionalInput::new(&subscriber);
    assert_eq!(input.value(), Some(&42));
    assert_eq!(input.header().unwrap().published_at, stamp);
    assert_eq!(subscriber.receive_errors(), 0);
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn same_timestamp_ipc_batches_preserve_publisher_indices_and_send_order() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    let first = plan.publisher_with_notification(2, Iox2Notification::Silent);
    let second = plan.publisher_with_notification(2, Iox2Notification::Silent);
    let capture = plan.subscriber(4);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut first = bindings.take_publisher(&first).unwrap();
    let mut second = bindings.take_publisher(&second).unwrap();
    let capture = bindings.take_subscriber(&capture).unwrap();
    let stamp = FrameworkTime::from_nanos(77);
    first.loan(10).unwrap().send();
    first.loan(11).unwrap().send();
    second.loan(20).unwrap().send();
    second.loan(21).unwrap().send();
    let mut predicted = Vec::new();
    first.visit_pending_headers(|mut h| {
        h.published_at = stamp;
        predicted.push(h);
    });
    second.visit_pending_headers(|mut h| {
        h.published_at = stamp;
        predicted.push(h);
    });
    first.flush(stamp);
    second.flush(stamp);
    capture.update();
    let mut actual = Vec::new();
    capture.inspect_messages(|_, m| actual.push((m.message, m.header)));
    actual.sort_by_key(|(value, _)| *value);
    assert_eq!(
        actual.iter().map(|(_, h)| *h).collect::<Vec<_>>(),
        predicted
    );
    assert_eq!(
        actual
            .iter()
            .map(|(_, h)| (h.publisher_index, h.batch_index))
            .collect::<Vec<_>>(),
        [(0, 0), (0, 1), (1, 0), (1, 1)]
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn type_and_service_setting_mismatches_are_reported() {
    let runtime = Iox2Runtime::new().unwrap();
    let name = name();
    let mut first = Iox2ChannelPlan::<u64>::new(&name, &runtime);
    first.publisher(1);
    let storage = first.allocate().unwrap();
    let mut wrong_type = Iox2ChannelPlan::<u32>::new(&name, &runtime);
    wrong_type.subscriber(1);
    assert!(matches!(
        wrong_type.allocate(),
        Err(StorageError::Transport(_))
    ));
    let config = Iox2ChannelConfig {
        buffer_capacity: 2048,
        max_borrowed_samples: 4096,
        ..Default::default()
    };
    let mut incompatible = Iox2ChannelPlan::<u64>::new(&name, &runtime).with_config(config);
    incompatible.subscriber(1);
    assert!(matches!(
        incompatible.allocate(),
        Err(StorageError::Transport(_))
    ));
    drop(storage);
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn data_notification_policy_preserves_deferred_commit_and_silent_explicit_signalling() {
    for policy in [
        Iox2Notification::Silent,
        Iox2Notification::Event(0),
        Iox2Notification::Event(7),
    ] {
        let runtime = Iox2Runtime::new().unwrap();
        let mut plan =
            Iox2ChannelPlan::<u64>::new(name(), &runtime).with_config(Iox2ChannelConfig {
                event_id_max_value: 7,
                max_notifiers: if policy == Iox2Notification::Silent {
                    1
                } else {
                    3
                },
                ..Default::default()
            });
        let pub_key = plan.publisher(2);
        plan.set_publisher_notification(&pub_key, policy).unwrap();
        let local_key = plan.publisher_with_notification(2, policy);
        let sub_key = plan.subscriber(2);
        let listener_key = plan.listener();
        let signal_key = plan.notifier_with_id(3);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        bindings
            .set_output_delivery(1, false, callback_iox2::OutputDelivery::Local)
            .unwrap();
        let mut local = bindings.take_publisher(&local_key).unwrap();
        assert_eq!(
            bindings.set_output_delivery(1, false, callback_iox2::OutputDelivery::Iox2),
            Err(callback::EndpointError::AlreadyTaken)
        );
        let mut publisher = bindings.take_publisher(&pub_key).unwrap();
        let subscriber = bindings.take_subscriber(&sub_key).unwrap();
        let mut signal = bindings.take_notifier(&signal_key).unwrap();
        let listener = bindings.take_listener(&listener_key).unwrap();
        let poll = || {
            let mut ids = Vec::new();
            listener
                .try_wait(|event| ids.push(event.id.as_value()))
                .unwrap();
            ids
        };

        publisher.loan(10).unwrap().send();
        subscriber.update();
        assert!(Iox2OptionalInput::new(&subscriber).value().is_none());
        assert!(poll().is_empty());
        publisher.discard_pending();
        publisher.flush(FrameworkTime::from_nanos(1));
        assert!(poll().is_empty());

        publisher.loan(42).unwrap().send();
        publisher.flush(FrameworkTime::from_nanos(2));
        subscriber.update();
        assert_eq!(Iox2OptionalInput::new(&subscriber).value(), Some(&42));
        assert_eq!(
            Iox2OptionalInput::new(&subscriber)
                .header()
                .unwrap()
                .published_at
                .to_nanoseconds(),
            2
        );
        assert_eq!(
            poll(),
            match policy {
                Iox2Notification::Silent => vec![],
                Iox2Notification::Event(id) => vec![id],
            }
        );

        Iox2NotifyOutput::new(&mut signal).send();
        signal.flush(FrameworkTime::from_nanos(2));
        assert_eq!(poll(), [3]);
        local.loan(99).unwrap().send();
        local.flush(FrameworkTime::from_nanos(3));
        subscriber.update();
        assert_eq!(Iox2OptionalInput::new(&subscriber).value(), Some(&42));
        assert!(poll().is_empty());
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn notification_plan_checks_ids_keys_and_only_budgets_enabled_notifiers() {
    let runtime = Iox2Runtime::new().unwrap();
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    plan.publisher_with_notification(1, Iox2Notification::Event(1));
    assert!(matches!(plan.allocate(), Err(StorageError::Transport(_))));
    let mut plan = Iox2ChannelPlan::<u64>::new(name(), &runtime).with_config(Iox2ChannelConfig {
        max_notifiers: 1,
        ..Default::default()
    });
    let key = plan.publisher_with_notification(1, Iox2Notification::Silent);
    plan.publisher_with_notification(1, Iox2Notification::Silent);
    plan.notifier();
    let mut other = Iox2ChannelPlan::<u64>::new(name(), &runtime);
    assert_eq!(
        other.set_publisher_notification(&key, Iox2Notification::Event(0)),
        Err(callback::EndpointError::WrongChannel)
    );
    let mut same_name = Iox2ChannelPlan::<u64>::new(plan.name(), &runtime);
    assert_eq!(
        same_name.set_publisher_notification(&key, Iox2Notification::Silent),
        Err(callback::EndpointError::InvalidIndex(0))
    );
    let storage = plan.allocate().unwrap();
    let _bindings = storage.bind().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn split_data_and_event_plans_share_service_notifications() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = name();
    let config = Iox2ChannelConfig {
        buffer_capacity: 2,
        max_borrowed_samples: 4,
        max_publishers: 1,
        max_subscribers: 1,
        max_nodes: 1,
        max_listeners: 1,
        max_notifiers: 1,
        event_id_max_value: 0,
    };
    let mut data_plan = Iox2ChannelPlan::<u64>::new(channel.clone(), &runtime);
    data_plan.set_config(config.clone());
    let publisher_key = data_plan.publisher(2);
    let subscriber_key = data_plan.subscriber(2);
    let mut event_plan = Iox2ChannelPlan::<()>::new(channel, &runtime);
    event_plan.set_config(config);
    let listener_key = event_plan.listener();

    let data_storage = data_plan.allocate().unwrap();
    let event_storage = event_plan.allocate().unwrap();
    let data_bindings = data_storage.bind().unwrap();
    let event_bindings = event_storage.bind().unwrap();
    let mut publisher = data_bindings.take_publisher(&publisher_key).unwrap();
    let subscriber = data_bindings.take_subscriber(&subscriber_key).unwrap();
    let listener = event_bindings.take_listener(&listener_key).unwrap();

    publisher.loan(42).unwrap().send();
    publisher.flush(FrameworkTime::from_nanos(1));
    let mut ids = Vec::new();
    listener
        .try_wait(|event| ids.push(event.id.as_value()))
        .unwrap();
    assert_eq!(ids, [0]);
    subscriber.update();
    assert_eq!(Iox2OptionalInput::new(&subscriber).value(), Some(&42));
}
