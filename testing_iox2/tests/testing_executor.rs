use callback::callback;
use callback::{Context, RequiredInput};
use callback_graph::{GraphBuilder, GraphPlan};
use callback_iox2::{Iox2Event, Iox2OptionalInput, Iox2Output, Iox2Runtime};
use iceoryx2::prelude::EventId;
use plugin_iox2::*;
use simulation_executor::StepError;
use std::sync::{Arc, Mutex};
use testing::UnitTestExecutor;
use testing_iox2::Iox2TestingExecutorExt;

type Observations = Arc<Mutex<Vec<(i64, u64, Vec<(usize, u64)>)>>>;
struct Observe {
    observations: Observations,
}
#[callback]
impl Observe {
    fn run(
        &self,
        input: Iox2OptionalInput<u64>,
        event: Iox2Event,
        #[cfw(trigger = false)] gate: RequiredInput<u64>,
        mut output: Iox2Output<u64>,
        context: &Context,
    ) {
        self.observations.lock().unwrap().push((
            context.now().to_nanoseconds(),
            *input.value().unwrap(),
            event
                .records()
                .map(|(id, count)| (id.as_value(), count))
                .collect(),
        ));
        *output = input.value().unwrap() + *gate;
        output.send();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn counted_events_survive_native_gating_and_capture_outlives_executor() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = format!("unit_fixture_in_{}", std::process::id());
    let out_channel = format!("unit_fixture_out_{}", std::process::id());
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let input_subscriber = plan.ipc_subscriber::<u64>(&channel, 1).unwrap();
    let input_publisher = plan.ipc_publisher::<u64>(&channel, 1).unwrap();
    let event = plan.event(&channel, 4).unwrap();
    let output_publisher = plan.ipc_publisher::<u64>(&out_channel, 1).unwrap();
    let capture_key = plan.ipc_subscriber::<u64>(&out_channel, 2).unwrap();
    let gate_subscriber = plan.native::<u64>("gate").unwrap().subscriber(1);
    let gate_publisher = plan.native::<u64>("gate").unwrap().publisher(1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut graph =
        GraphBuilder::with_channel_names([channel.as_str(), out_channel.as_str(), "gate"]);
    graph.add_scheduled_callback(
        "observe",
        callback_graph::CallbackSchedule::input_triggered()
            .with_execution_duration(std::time::Duration::ZERO),
        || {
            let declaration = ObserveDeclaration::from_keys(
                input_subscriber.clone(),
                event.clone(),
                gate_subscriber.clone(),
                output_publisher.clone(),
            );
            Ok(Observe {
                observations: observations.clone(),
            }
            .bind(
                declaration,
                bindings.ipc::<u64>(&channel)?,
                bindings.events(&channel)?,
                bindings.native::<u64>("gate")?,
                bindings.ipc::<u64>(&out_channel)?,
            )?)
        },
    );
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let mut executor = UnitTestExecutor::new_with_graph(graph, Default::default());
    let sender = executor.add_iox2_test_publisher(
        bindings
            .ipc::<u64>(&channel)
            .unwrap()
            .take_publisher(&input_publisher)
            .unwrap(),
    );
    let events = executor.add_iox2_test_notifier(&channel);
    let mut gate_sender = executor.add_test_publisher(
        bindings
            .native::<u64>("gate")
            .unwrap()
            .take_publisher(&gate_publisher)
            .unwrap(),
    );
    let capture = executor.add_iox2_test_subscriber(
        bindings
            .ipc::<u64>(&out_channel)
            .unwrap()
            .take_subscriber(&capture_key)
            .unwrap(),
    );
    sender.send(77);
    events.notify(EventId::new(9), 5);
    assert!(executor.step().executed.is_empty());
    assert!(observations.lock().unwrap().is_empty());
    gate_sender.send(11);
    assert_eq!(executor.step().executed, [0]);
    assert!(executor.step().executed.is_empty());
    assert_eq!(*observations.lock().unwrap(), [(0, 77, vec![(9, 5)])]);
    let messages = capture.messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message, 88);
    assert_eq!(messages[0].header.published_at.to_nanoseconds(), 0);
    assert!(capture.messages().is_empty());
    sender.send(78);
    events.notify(EventId::new(4), 2);
    executor.step();
    drop(executor);
    assert_eq!(capture.messages()[0].message, 89);
    assert!(std::panic::catch_unwind(|| events.notify(EventId::new(0), 1)).is_err());
}

#[test]
fn unknown_event_channel_returns_error_and_poisons_session() {
    let mut executor =
        UnitTestExecutor::new_with_graph(GraphBuilder::new().build().unwrap(), Default::default());
    let events = executor.add_iox2_test_notifier("missing");
    events.notify(EventId::new(0), 1);
    assert!(matches!(
        executor.try_step(),
        Err(StepError::UnknownEventChannel(_))
    ));
    assert!(matches!(executor.try_step(), Err(StepError::Poisoned)));
}
