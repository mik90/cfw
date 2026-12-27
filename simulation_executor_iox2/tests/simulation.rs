use callback::Context;
use callback::callback;
use callback::time::FrameworkTime;
use callback_graph::{GraphBuilder, GraphPlan};
use callback_iox2::{Iox2Event, Iox2OptionalInput, Iox2Runtime};
use plugin_iox2::*;
use simulation_executor::SimulationState;
use simulation_executor_iox2::Iox2SimulationExt;
use std::sync::{Arc, Mutex};

type Observation = (i64, u64, i64, u64);
struct Observe {
    samples: Arc<Mutex<Vec<Observation>>>,
}
#[callback]
impl Observe {
    fn run(&self, input: Iox2OptionalInput<u64>, event: Iox2Event, context: &Context) {
        self.samples.lock().unwrap().push((
            context.now().to_nanoseconds(),
            *input.value().unwrap(),
            input.header().unwrap().published_at.to_nanoseconds(),
            event.count(),
        ));
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn timestamped_data_and_counted_events_are_injected_without_duplicate_notifications() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = format!("cfw_sim_injection_{}", std::process::id());
    let mirror = callback_iox2::event_mirror_channel(&channel);
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let input = plan.ipc_subscriber::<u64>(&channel, 1).unwrap();
    let publisher_key = plan.ipc_publisher::<u64>(&channel, 1).unwrap();
    let event = plan.event(&channel, 1).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let publisher = Arc::new(Mutex::new(
        bindings
            .ipc::<u64>(&channel)
            .unwrap()
            .take_publisher(&publisher_key)
            .unwrap(),
    ));
    let samples = Arc::new(Mutex::new(Vec::new()));
    let mut builder = GraphBuilder::with_channel_names([channel.as_str(), mirror.as_str()]);
    builder.add_scheduled_callback(
        "observe",
        callback_graph::CallbackSchedule::input_triggered()
            .with_execution_duration(std::time::Duration::ZERO),
        || {
            let declaration = ObserveDeclaration::from_keys(input.clone(), event.clone());
            Ok(Observe {
                samples: samples.clone(),
            }
            .bind(
                declaration,
                bindings.ipc::<u64>(&channel)?,
                bindings.events(&channel)?,
            )?)
        },
    );
    let mut graph = builder.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let mut simulation = SimulationState::new(graph).unwrap();
    for (time, value, count) in [(10, 42, 3), (20, 84, 2)] {
        let time = FrameworkTime::from_nanos(time);
        simulation
            .schedule_iox2_input(time, publisher.clone(), value)
            .unwrap();
        simulation
            .schedule_event(time, &channel, iceoryx2::prelude::EventId::new(0), count)
            .unwrap();
    }
    simulation.run_until_idle(10).unwrap();
    assert_eq!(*samples.lock().unwrap(), [(10, 42, 10, 3), (20, 84, 20, 2)]);
    // Silent data injection must not leave a duplicate kernel notification.
    assert!(simulation.step().unwrap().executed.is_empty());
}
