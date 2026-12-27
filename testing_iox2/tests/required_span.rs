use callback::callback;
use callback_iox2::{Iox2Event, Iox2RequiredSpanInput, Iox2Runtime};
use iceoryx2::prelude::EventId;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use testing::UnitTestExecutorBuilder;
use testing_iox2::Iox2TestingBuilderExt;

fn channel() -> String {
    format!("cfw_required_span_iox2_{}", std::process::id())
}

type Observations = Arc<Mutex<Vec<(usize, Vec<u64>, usize, u64)>>>;
struct RequiredSpanProbe {
    observations: Observations,
}
#[callback]
impl RequiredSpanProbe {
    fn run(
        &self,
        #[cfw(
            channel = channel(),
            capacity = 4,
            min_count = 2,
            keep_across_runs = false
        )]
        input: Iox2RequiredSpanInput<u64>,
        #[cfw(channel = channel())] events: Iox2Event,
    ) {
        self.observations.lock().unwrap().push((
            input.len(),
            input
                .inputs()
                .map(|message| message.message)
                .collect::<Vec<_>>(),
            input.min_count(),
            events.count(),
        ));
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn required_iox2_span_gates_until_min_count_and_clears_batch() {
    let observations = Arc::new(Mutex::new(Vec::new()));
    let mut builder = UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
    builder.add_callback(
        "required_span_probe",
        RequiredSpanProbe {
            observations: observations.clone(),
        },
        Duration::ZERO,
    );
    let mut input = builder.add_iox2_test_publisher::<u64>(&channel());
    let mut events = builder.add_iox2_test_notifier(&channel());
    builder.run(|mut executor| {
        events.notify(EventId::new(7), 5);
        input.send(10);
        assert!(executor.step().executed.is_empty());
        assert!(observations.lock().unwrap().is_empty());

        input.send(20);
        assert_eq!(executor.step().executed, [0]);
        assert_eq!(*observations.lock().unwrap(), [(2, vec![10, 20], 2, 5)]);

        events.notify(EventId::new(8), 3);
        assert!(executor.step().executed.is_empty());
        input.send(30);
        input.send(40);
        assert_eq!(executor.step().executed, [0]);
        assert_eq!(
            *observations.lock().unwrap(),
            [(2, vec![10, 20], 2, 5), (2, vec![30, 40], 2, 3)]
        );
        assert!(executor.step().executed.is_empty());
    });
}
