use callback::{ChannelPlan, message::MessageHeader, time::FrameworkTime};
use callback_graph::{GraphBuilder, GraphPlan};
use callback_iox2::{Iox2NotifyOutput, Iox2Runtime};
use logging::{CapturePlan, FlushTrigger, LogFileWriter, LoggingScope};
use plugin_iox2::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Writer(Arc<AtomicUsize>);
impl LogFileWriter for Writer {
    fn store_message(
        &mut self,
        _: &str,
        _: &MessageHeader,
        body: &[u8],
    ) -> Result<(), logging::BoxedLogError> {
        assert_eq!(body, b"42");
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn write_artifact(&mut self, _: &str, _: &[u8]) -> Result<(), logging::BoxedLogError> {
        Ok(())
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and live workers")]
fn real_ipc_event_requests_a_flush_without_data_arrival_triggering_it() {
    let runtime = Iox2Runtime::new().unwrap();
    let name = format!("cfw_scheduled_flush_{}", std::process::id());
    let mirror = callback_iox2::event_mirror_channel(&name);
    let mut data = ChannelPlan::<u64>::new("data");
    let publisher = data.publisher(1);
    let capture = CapturePlan::declare(&mut data, 1);
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let trigger = plan.event(&name, 4).unwrap();
    let notifier = plan.notifier(&name).unwrap();
    let storage = data.allocate().unwrap();
    let event_storage = plan.allocate().unwrap();
    let data = storage.bind();
    let events = event_storage.bind().unwrap();
    let mut publisher = data.take_publisher(&publisher).unwrap();
    let mut notifier = events
        .events(&name)
        .unwrap()
        .take_notifier(&notifier)
        .unwrap();
    let messages = Arc::new(AtomicUsize::new(0));
    let logger = LoggingScope::new(
        Writer(messages.clone()),
        vec![capture.bind(&data).unwrap()],
        1,
    );
    let status = logger.status();
    let mut graph = GraphBuilder::with_channel_names(["data", name.as_str(), mirror.as_str()])
        .build()
        .unwrap();
    events.build_plugin_runtimes(&mut graph).unwrap();
    let graph = logger
        .attach_event(
            graph,
            vec![FlushTrigger::ipc(
                events.events(&name).unwrap().take_event(&trigger).unwrap(),
            )],
        )
        .unwrap();
    publisher.publish(42).unwrap();
    publisher.flush(FrameworkTime::from_nanos(0));
    live_executor::LiveExecutor::new(
        callback_graph::ThreadPoolConfig::try_from(1).unwrap(),
        graph,
    )
    .unwrap()
    .run_with(|stop| {
        assert_eq!(messages.load(Ordering::SeqCst), 0);
        Iox2NotifyOutput::new(&mut notifier).send();
        notifier.flush(FrameworkTime::from_nanos(1));
        let start = std::time::Instant::now();
        while messages.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        stop.request_stop();
    })
    .unwrap();
    assert!(status.errors().is_empty());
    assert_eq!(messages.load(Ordering::SeqCst), 1);
}
