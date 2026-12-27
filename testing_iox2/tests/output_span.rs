use callback::callback;
use callback_iox2::Iox2Runtime;
use callback_iox2::*;
use iceoryx2::prelude::EventId;
use std::time::Duration;
use testing::UnitTestExecutorBuilder;
use testing_iox2::Iox2TestingBuilderExt;

fn event_channel() -> String {
    format!("cfw_output_span_event_{}", std::process::id())
}

fn output_channel() -> String {
    format!("cfw_output_span_out_{}", std::process::id())
}

struct SpanProbe;
#[callback]
impl SpanProbe {
    fn run(
        &self,
        #[cfw(channel = event_channel())] events: Iox2Event,
        #[cfw(channel = output_channel(), capacity = 4)] output: Iox2OutputSpan<u64>,
    ) {
        let count = events.count();
        let second = output
            .take_entry_uninit()
            .expect("output span should have a slot")
            .write(count + 1);
        second.send();
        let first = output
            .take_entry(count)
            .expect("output span should have a slot");
        first.send();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn iox2_output_span_works_through_macro_binding() {
    let mut builder = UnitTestExecutorBuilder::new().with_iox2_runtime(Iox2Runtime::new().unwrap());
    builder.add_callback("span_probe", SpanProbe, Duration::ZERO);
    let mut events = builder.add_iox2_test_notifier(&event_channel());
    let output = builder.add_iox2_test_subscriber::<u64>(&output_channel());
    builder.run(|mut executor| {
        events.notify(EventId::new(0), 3);
        executor.step();
        let mut values = Vec::new();
        output.consume(&executor, |_, message| values.push(message.message));
        assert_eq!(values, [4, 3]);
        assert!(executor.step().executed.is_empty());
    });
}
