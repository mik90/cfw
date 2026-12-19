use callback::Input;
use callback::callback;
use callback::executor::{ExecutorStopToken, TimeSource};
use callback::foreign_input::{
    ForeignInputError, ForeignInputPublisher, ForeignInputSource, ForeignInputStopError,
};
use callback::time::FrameworkTime;
use callback_graph::{ApplicationBuilder, ThreadPoolConfig, ThreadPoolConfigList};
use live_executor::{LiveExecutor, LiveExecutorError, ThreadFailure};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const WAKEUPS: &str = "wakeups";
const CAPACITY: usize = 4;

#[derive(Clone, Default)]
struct Accumulator {
    total: Arc<AtomicU64>,
}

#[callback]
impl Accumulator {
    fn run(&self, #[cfw(channel = WAKEUPS, trigger = true)] wakeups: Input<u64>) {
        for message in wakeups.inputs() {
            self.total.fetch_add(message.message, Ordering::Relaxed);
        }
    }
}

fn add_accumulator(app: &mut ApplicationBuilder, total: &Arc<AtomicU64>) {
    app.add_callback(
        "accumulator",
        Accumulator {
            total: Arc::clone(total),
        },
    );
}

struct ImmediateSource<'a> {
    publisher: ForeignInputPublisher<'a, u64>,
}

struct FixedClock;
impl TimeSource for FixedClock {
    fn now(&self) -> FrameworkTime {
        FrameworkTime::from_nanos(7)
    }
}

impl ForeignInputSource for ImmediateSource<'_> {
    fn name(&self) -> &str {
        "immediate"
    }

    fn run(
        &mut self,
        stop: &dyn ExecutorStopToken,
        clock: &dyn TimeSource,
    ) -> Result<(), ForeignInputError> {
        self.publisher
            .send(42, clock)
            .map_err(|error| format!("publish failed: {error:?}"))?;
        stop.wait();
        Ok(())
    }
}

#[test]
fn foreign_source_publishes_and_stops_with_the_executor()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let total = Arc::new(AtomicU64::new(0));
    let mut app = ApplicationBuilder::new();
    add_accumulator(&mut app, &total);
    let mut plan = app.plan()?;
    let key = plan.foreign_input::<u64>(WAKEUPS, CAPACITY)?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;
    let graph = graph.with_foreign_input_source(&bindings, move |b| {
        let publisher = b.foreign_input(&key)?;
        Ok(ImmediateSource { publisher })
    })?;

    let executor = LiveExecutor::new_multi_pool_with_time(
        ThreadPoolConfigList::from(ThreadPoolConfig::try_from(1)?),
        graph,
        FixedClock,
    )?;
    executor.run_with(|stop| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while total.load(Ordering::Relaxed) < 42 {
            assert!(
                !stop.is_stopped(),
                "executor stopped before the source published"
            );
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the source"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    })?;
    assert_eq!(total.load(Ordering::Relaxed), 42);
    Ok(())
}

struct FailingSource<'a> {
    _publisher: ForeignInputPublisher<'a, u64>,
}

impl ForeignInputSource for FailingSource<'_> {
    fn name(&self) -> &str {
        "failing"
    }

    fn run(
        &mut self,
        _stop: &dyn ExecutorStopToken,
        _clock: &dyn TimeSource,
    ) -> Result<(), ForeignInputError> {
        Err("boom".into())
    }
}

#[test]
fn foreign_source_run_failure_is_reported() -> Result<(), Box<dyn std::error::Error + Send + Sync>>
{
    let total = Arc::new(AtomicU64::new(0));
    let mut app = ApplicationBuilder::new();
    add_accumulator(&mut app, &total);
    let mut plan = app.plan()?;
    let key = plan.foreign_input::<u64>(WAKEUPS, CAPACITY)?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;
    let graph = graph.with_foreign_input_source(&bindings, move |b| {
        Ok(FailingSource {
            _publisher: b.foreign_input(&key)?,
        })
    })?;

    let executor = LiveExecutor::new(ThreadPoolConfig::try_from(1)?, graph)?;
    let error = executor
        .run_with(|stop| stop.wait())
        .expect_err("source failure is reported");
    match error {
        LiveExecutorError::Threads(failures) => assert!(matches!(
            &failures[..],
            [ThreadFailure::ForeignInput { thread, reason }]
                if thread == "cfw_foreign_failing" && reason == "boom"
        )),
        other => panic!("unexpected error: {other:?}"),
    }
    Ok(())
}

struct StopFailingSource<'a> {
    _publisher: ForeignInputPublisher<'a, u64>,
}

impl ForeignInputSource for StopFailingSource<'_> {
    fn name(&self) -> &str {
        "stop_failing"
    }

    fn run(
        &mut self,
        stop: &dyn ExecutorStopToken,
        _clock: &dyn TimeSource,
    ) -> Result<(), ForeignInputError> {
        stop.wait();
        Ok(())
    }

    fn stop(&mut self) -> Result<(), ForeignInputStopError> {
        Err("stop boom".into())
    }
}

#[test]
fn foreign_source_stop_failure_is_reported() -> Result<(), Box<dyn std::error::Error + Send + Sync>>
{
    let total = Arc::new(AtomicU64::new(0));
    let mut app = ApplicationBuilder::new();
    add_accumulator(&mut app, &total);
    let mut plan = app.plan()?;
    let key = plan.foreign_input::<u64>(WAKEUPS, CAPACITY)?;
    let storage = plan.allocate()?;
    let (graph, bindings) = storage.bind_and_build()?;
    let graph = graph.with_foreign_input_source(&bindings, move |b| {
        Ok(StopFailingSource {
            _publisher: b.foreign_input(&key)?,
        })
    })?;

    let executor = LiveExecutor::new(ThreadPoolConfig::try_from(1)?, graph)?;
    let error = executor
        .run_with(|_| ())
        .expect_err("stop failure is reported");
    match error {
        LiveExecutorError::Threads(failures) => assert!(matches!(
            &failures[..],
            [ThreadFailure::ForeignInputStop { thread, reason }]
                if thread == "cfw_foreign_stop_failing" && reason == "stop boom"
        )),
        other => panic!("unexpected error: {other:?}"),
    }
    Ok(())
}
