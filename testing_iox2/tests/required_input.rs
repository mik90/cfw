use callback::callback;
use callback_iox2::{Iox2Event, Iox2RequiredInput, Iox2Runtime};
use iceoryx2::prelude::EventId;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use testing::UnitTestExecutorBuilder;
use testing_iox2::Iox2TestingBuilderExt;

fn channel() -> String {
    format!("cfw_required_iox2_{}", std::process::id())
}

type Observations = Arc<Mutex<Vec<(u64, i64, u64)>>>;
struct RequiredProbe {
    observations: Observations,
}
#[callback]
impl RequiredProbe {
    fn run(
        &self,
        #[cfw(channel = channel(), keep_across_runs = false)] input: Iox2RequiredInput<u64>,
        #[cfw(channel = channel())] events: Iox2Event,
    ) {
        self.observations.lock().unwrap().push((
            *input,
            input.header().published_at.to_nanoseconds(),
            events.count(),
        ));
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_input_gates_callbacks_until_data_is_prepared() {
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut builder = UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
    builder.add_callback(
        "required_probe",
        RequiredProbe {
            observations: observations.clone(),
        },
        Duration::ZERO,
    );
    let mut input = builder.add_iox2_test_publisher::<u64>(&channel());
    let mut events = builder.add_iox2_test_notifier(&channel());
    builder.run(|mut executor| {
        events.notify(EventId::new(7), 5);
        assert!(executor.step().executed.is_empty());
        assert!(observations.lock().unwrap().is_empty());

        input.send(42);
        assert_eq!(executor.step().executed, [0]);
        assert_eq!(*observations.lock().unwrap(), [(42, 0, 5)]);

        events.notify(EventId::new(8), 2);
        assert!(executor.step().executed.is_empty());
        input.send(43);
        assert_eq!(executor.step().executed, [0]);
        assert_eq!(*observations.lock().unwrap(), [(42, 0, 5), (43, 0, 2)]);
        assert!(executor.step().executed.is_empty());
    });
}
