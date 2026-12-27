#[cfg(feature = "cxx")]
mod input_span {
    use std::time::Duration;

    use callback_cxx_tests::{
        INPUT_SPAN_IN_CHANNEL, INPUT_SPAN_OUT_CHANNEL, IOX2_EVENT_CHANNEL, IOX2_IN_CHANNEL,
        IOX2_NOTIFY_SEEN_CHANNEL, IOX2_OUT_CHANNEL, IOX2_REPEATED_EVENT, IOX2_REPEATED_IN_A,
        IOX2_REPEATED_IN_B, IOX2_REPEATED_OUT_A, IOX2_REPEATED_OUT_B, IOX2_REQUIRED_EVENT_CHANNEL,
        IOX2_REQUIRED_IN_CHANNEL, IOX2_REQUIRED_OUT_CHANNEL, IOX2_REQUIRED_SPAN_IN_CHANNEL,
        IOX2_SPAN_EVENT_CHANNEL, IOX2_SPAN_IN_CHANNEL, IOX2_SPAN_OUT_CHANNEL, InputSpanProbe,
        Iox2Observer, Iox2Probe, Iox2RepeatedProbe, Iox2RequiredProbe, Iox2SpanProbe,
        REQUIRED_SPAN_IN_CHANNEL, REQUIRED_SPAN_OUT_CHANNEL, RepeatedProbe, RequiredSpanProbe,
        StopProbe,
    };
    use callback_iox2::{EventId, Iox2Runtime};
    use testing::UnitTestExecutorBuilder;
    use testing_iox2::Iox2TestingBuilderExt;

    #[test]
    fn input_span_pop_and_clear() {
        let mut builder = UnitTestExecutorBuilder::new();
        builder.add_callback("probe", InputSpanProbe::new(), Duration::from_millis(1));
        let mut input = builder.add_test_publisher::<u64>(INPUT_SPAN_IN_CHANNEL);
        let output = builder.add_test_subscriber::<String>(INPUT_SPAN_OUT_CHANNEL);
        let mut reports = Vec::new();
        builder.run(|mut executor| {
            for value in 10..14 {
                input.send(value);
            }
            executor.step();
            output.consume(&executor, |_, message| {
                reports.push(message.message.clone());
            });
        });
        assert_eq!(
            reports,
            vec!["4:10:1:3:11:0:0:probe:input_span_in:0:0:probe:1".to_string()]
        );
    }

    #[test]
    fn required_span_waits_for_min_count() {
        let mut builder = UnitTestExecutorBuilder::new();
        builder.add_callback(
            "required_span_probe",
            RequiredSpanProbe::new(),
            Duration::from_millis(1),
        );
        let mut input = builder.add_test_publisher::<u64>(REQUIRED_SPAN_IN_CHANNEL);
        let output = builder.add_test_subscriber::<String>(REQUIRED_SPAN_OUT_CHANNEL);
        let mut reports = Vec::new();
        builder.run(|mut executor| {
            input.send(10);
            executor.step();
            assert_eq!(output.consume(&executor, |_, _| panic!("not ready")), 0);

            input.send(20);
            executor.step();
            output.consume(&executor, |_, message| {
                reports.push(message.message.clone())
            });

            for value in [30, 40, 50] {
                input.send(value);
            }
            executor.step();
            output.consume(&executor, |_, message| {
                reports.push(message.message.clone())
            });
        });
        assert_eq!(reports, ["2:10:20", "3:30:40:50"]);
    }

    #[test]
    fn repeated_proxies_access_configured_slots_and_outputs() {
        let mut builder = UnitTestExecutorBuilder::new();
        let registration = builder.add_callback(
            "repeated_probe",
            RepeatedProbe::new(),
            Duration::from_nanos(1),
        );
        registration.input_channels("required", ["req-a", "req-b"]);
        registration.input_channels("optional", ["opt-a", "opt-b"]);
        registration.output_channels("results", ["res-a", "res-b"]);

        let mut req_a = builder.add_test_publisher::<u64>("req-a");
        let mut req_b = builder.add_test_publisher::<u64>("req-b");
        let mut opt_a = builder.add_test_publisher::<u64>("opt-a");
        let res_a = builder.add_test_subscriber::<String>("res-a");
        let res_b = builder.add_test_subscriber::<String>("res-b");

        let mut reports = Vec::new();
        builder.run(|mut executor| {
            req_a.send(1);
            executor.step();
            assert_eq!(res_a.consume(&executor, |_, _| panic!("not ready")), 0);
            assert_eq!(res_b.consume(&executor, |_, _| panic!("not ready")), 0);

            req_b.send(10);
            opt_a.send(5);
            executor.step();
            res_a.consume(&executor, |_, message| {
                reports.push(message.message.clone())
            });
            res_b.consume(&executor, |_, message| {
                reports.push(message.message.clone())
            });

            req_a.send(2);
            req_b.send(20);
            executor.step();
            res_a.consume(&executor, |_, message| {
                reports.push(message.message.clone())
            });
            res_b.consume(&executor, |_, message| {
                reports.push(message.message.clone())
            });
        });
        assert_eq!(
            reports,
            vec![
                "0=1;1=10;|0=5:1:5:p:p;1=none;0".to_string(),
                "0=1;1=10;|0=5:1:5:p:p;1=none;1".to_string(),
                "0=2;1=20;|0=none;1=none;0".to_string(),
                "0=2;1=20;|0=none;1=none;1".to_string(),
            ]
        );
    }

    #[test]
    fn iox2_single_data_event_and_notification_proxies() {
        let mut builder =
            UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
        builder.add_callback("iox2_probe", Iox2Probe::new(), Duration::from_nanos(1));
        builder.add_callback(
            "iox2_observer",
            Iox2Observer::new(),
            Duration::from_nanos(1),
        );
        let mut input = builder.add_iox2_test_publisher::<u64>(IOX2_IN_CHANNEL);
        let mut events = builder.add_iox2_test_notifier(IOX2_EVENT_CHANNEL);
        let output = builder.add_iox2_test_subscriber::<u64>(IOX2_OUT_CHANNEL);
        let seen = builder.add_iox2_test_subscriber::<u64>(IOX2_NOTIFY_SEEN_CHANNEL);

        let mut reports = Vec::new();
        let mut seen_counts = Vec::new();
        builder.run(|mut executor| {
            input.send(7);
            events.notify(EventId::new(5), 3);
            for _ in 0..8 {
                executor.step();
            }
            output.consume(&executor, |_, message| reports.push(message.message));
            seen.consume(&executor, |_, message| seen_counts.push(message.message));
        });

        let expected = 7u64 * 100_000_000
            + 7 * 1_000_000
            + 5 * 10_000
            + 3 * 100
            + 3 * 10
            + 1
            + (1u64 << 40)
            + (1u64 << 41)
            + (1u64 << 42);
        assert_eq!(reports, [expected]);
        assert_eq!(seen_counts, [101]);
    }

    #[test]
    fn iox2_repeated_inputs_and_outputs() {
        let mut builder =
            UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
        builder
            .add_callback(
                "iox2_repeated_probe",
                Iox2RepeatedProbe::new(),
                Duration::from_nanos(1),
            )
            .input_channels("inputs", [IOX2_REPEATED_IN_A, IOX2_REPEATED_IN_B])
            .output_channels("results", [IOX2_REPEATED_OUT_A, IOX2_REPEATED_OUT_B]);
        let mut in_a = builder.add_iox2_test_publisher::<u64>(IOX2_REPEATED_IN_A);
        let mut in_b = builder.add_iox2_test_publisher::<u64>(IOX2_REPEATED_IN_B);
        let mut events = builder.add_iox2_test_notifier(IOX2_REPEATED_EVENT);
        let out_a = builder.add_iox2_test_subscriber::<u64>(IOX2_REPEATED_OUT_A);
        let out_b = builder.add_iox2_test_subscriber::<u64>(IOX2_REPEATED_OUT_B);

        let mut reports_a = Vec::new();
        let mut reports_b = Vec::new();
        builder.run(|mut executor| {
            in_a.send(10);
            in_b.send(20);
            events.notify(EventId::new(0), 1);
            for _ in 0..8 {
                executor.step();
            }
            out_a.consume(&executor, |_, message| reports_a.push(message.message));
            out_b.consume(&executor, |_, message| reports_b.push(message.message));
        });

        // Incoming data is published through the simulation fixtures at time 0,
        // and the event notification triggers the callback once.
        assert_eq!(reports_a, [30]);
        assert_eq!(reports_b, [31]);
    }

    #[test]
    fn cxx_callback_can_stop_live_executor() {
        let mut app = callback_graph::ApplicationBuilder::new();
        app.add_callback("stop_probe", StopProbe::new())
            .schedule(callback_graph::CallbackSchedule::on_start());
        let storage = app.plan().unwrap().allocate().unwrap();
        let (graph, _bindings) = storage.bind_and_build().unwrap();
        let executor = live_executor::LiveExecutor::new(
            callback_graph::ThreadPoolConfig::try_from(1).unwrap(),
            graph,
        )
        .unwrap();
        let stop = executor.stop_signal();
        executor.run().unwrap();
        assert!(stop.is_stopped());
    }

    #[test]
    fn iox2_required_input_gates_until_data_and_event() {
        let mut builder =
            UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
        builder.add_callback(
            "iox2_required_probe",
            Iox2RequiredProbe::new(),
            Duration::from_nanos(1),
        );
        let mut input = builder.add_iox2_test_publisher::<u64>(IOX2_REQUIRED_IN_CHANNEL);
        let mut events = builder.add_iox2_test_notifier(IOX2_REQUIRED_EVENT_CHANNEL);
        let output = builder.add_iox2_test_subscriber::<u64>(IOX2_REQUIRED_OUT_CHANNEL);

        let mut reports = Vec::new();
        builder.run(|mut executor| {
            events.notify(EventId::new(1), 2);
            for _ in 0..4 {
                executor.step();
            }
            assert_eq!(output.consume(&executor, |_, _| panic!("not ready")), 0);

            input.send(7);
            for _ in 0..4 {
                executor.step();
            }
            output.consume(&executor, |_, message| reports.push(message.message));

            events.notify(EventId::new(2), 1);
            for _ in 0..4 {
                executor.step();
            }
            assert_eq!(output.consume(&executor, |_, _| panic!("not ready")), 0);
        });
        assert_eq!(reports, [72]);
    }

    fn span_report(span_values: [u64; 2], required_values: [u64; 2]) -> u64 {
        let mut report = span_values.len() as u64;
        for value in [
            required_values.len() as u64,
            span_values[0],
            span_values[0],
            span_values[1],
            required_values[0],
            required_values[0],
            required_values[1],
        ] {
            report = report * 100 + value;
        }
        report * 4 + 3
    }

    #[test]
    fn iox2_spans_expose_batches_and_required_span_gates_on_min_count() {
        let mut builder =
            UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
        builder.add_callback(
            "iox2_span_probe",
            Iox2SpanProbe::new(),
            Duration::from_nanos(1),
        );
        let mut span_input = builder.add_iox2_test_publisher::<u64>(IOX2_SPAN_IN_CHANNEL);
        let mut required_input =
            builder.add_iox2_test_publisher::<u64>(IOX2_REQUIRED_SPAN_IN_CHANNEL);
        let mut events = builder.add_iox2_test_notifier(IOX2_SPAN_EVENT_CHANNEL);
        let output = builder.add_iox2_test_subscriber::<u64>(IOX2_SPAN_OUT_CHANNEL);

        let mut reports = Vec::new();
        builder.run(|mut executor| {
            span_input.send(1);
            span_input.send(2);
            required_input.send(10);
            events.notify(EventId::new(1), 1);
            for _ in 0..4 {
                executor.step();
            }
            assert_eq!(output.consume(&executor, |_, _| panic!("not ready")), 0);

            required_input.send(20);
            for _ in 0..4 {
                executor.step();
            }
            output.consume(&executor, |_, message| reports.push(message.message));

            events.notify(EventId::new(2), 1);
            for _ in 0..4 {
                executor.step();
            }
            assert_eq!(output.consume(&executor, |_, _| panic!("not ready")), 0);

            span_input.send(3);
            span_input.send(4);
            required_input.send(30);
            required_input.send(40);
            events.notify(EventId::new(3), 1);
            for _ in 0..4 {
                executor.step();
            }
            output.consume(&executor, |_, message| reports.push(message.message));
        });
        let first = span_report([1, 2], [10, 20]);
        let second = span_report([3, 4], [30, 40]);
        assert_eq!(reports, [first + 1, first, second + 1, second]);
    }
}
