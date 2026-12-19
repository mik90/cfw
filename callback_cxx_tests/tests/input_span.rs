#[cfg(feature = "cxx")]
mod input_span {
    use std::time::Duration;

    use callback_cxx_tests::{
        INPUT_SPAN_IN_CHANNEL, INPUT_SPAN_OUT_CHANNEL, InputSpanProbe, RepeatedProbe, StopProbe,
    };
    use testing::UnitTestExecutorBuilder;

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
            vec!["4:10:1:3:11:0:0:probe:input_span_in:0:0".to_string()]
        );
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
}
