#![cfg(feature = "iceoryx2")]
use callback::Context;
use callback::iox2::{Iox2ChannelPlan, Iox2Event, Iox2OptionalInput, Iox2Runtime};
use callback::time::FrameworkTime;
use callback_graph::GraphBuilder;
use callback_macros::callback;
use simulation_executor::SimulationState;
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
    let mut plan = Iox2ChannelPlan::new(&channel, &runtime);
    let declaration = ObserveDeclaration::from_keys(plan.subscriber(1), plan.events(1));
    let publisher = plan.publisher(1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let publisher = Arc::new(Mutex::new(bindings.take_publisher(&publisher).unwrap()));
    let samples = Arc::new(Mutex::new(Vec::new()));
    let mut builder = GraphBuilder::with_channel_names([storage.name()]);
    builder.add_scheduled_callback(
        "observe",
        callback_graph::CallbackSchedule::input_triggered()
            .with_execution_duration(std::time::Duration::ZERO),
        || {
            Ok(Observe {
                samples: samples.clone(),
            }
            .bind(declaration, &bindings, &bindings)?)
        },
    );
    let mut simulation = SimulationState::new(builder.build().unwrap()).unwrap();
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
    // Real listeners are also polled: silent data injection must not leave a
    // duplicate kernel notification that schedules a later invocation.
    assert!(simulation.step().unwrap().executed.is_empty());
}
