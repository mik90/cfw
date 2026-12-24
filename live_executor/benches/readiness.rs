//! End-to-end required-input readiness scheduling through the live executor.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use callback::execution_log_schema::{EndpointDescriptor, LoggedMessage};
use callback::executor::TimeSource;
use callback::time::FrameworkTime;
use callback::wake::WakeHandle;
use callback::{Callback, CallbackError, Context, LoanError, RepeatedRequiredInput, callback};
use callback_graph::{
    BuildError, CallbackBinding, CallbackDefinition, CallbackRegistration, CallbackSchedule,
    ChannelOverrides, GraphPlan, ThreadPoolConfigList,
};
use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use crossbeam::channel::{self, Sender};
use live_executor::LiveExecutor;

struct FixedClock;

impl TimeSource for FixedClock {
    fn now(&self) -> FrameworkTime {
        FrameworkTime::from_nanos(1)
    }
}

struct FanIn {
    completed: Sender<()>,
}

#[callback]
impl FanIn {
    fn run(&mut self, #[cfw(capacity = 1, trigger = true)] inputs: RepeatedRequiredInput<u64>) {
        for mut input in inputs.iter() {
            input.clear();
        }
        self.completed.send(()).unwrap();
    }
}

#[derive(Default)]
struct Counters {
    prepare_attempts: AtomicUsize,
    executions: AtomicUsize,
}

struct ProbeCallback<'a> {
    inner: Box<dyn Callback + 'a>,
    counters: Arc<Counters>,
}

impl Callback for ProbeCallback<'_> {
    fn outputs_are_local(&self) -> bool {
        self.inner.outputs_are_local()
    }
    fn reset_inputs(&mut self) -> Result<(), CallbackError> {
        self.inner.reset_inputs()
    }
    fn has_triggering_inputs(&self) -> bool {
        self.inner.has_triggering_inputs()
    }
    fn required_input_slots(&self) -> usize {
        self.inner.required_input_slots()
    }
    fn recording_endpoints(&self) -> Option<Vec<EndpointDescriptor>> {
        self.inner.recording_endpoints()
    }
    fn visit_prepared_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.inner.visit_prepared_messages(visit);
    }
    fn visit_pending_messages(&self, visit: &mut dyn FnMut(LoggedMessage)) {
        self.inner.visit_pending_messages(visit);
    }
    fn set_waker(&mut self, wake: WakeHandle) {
        self.inner.set_waker(wake);
    }
    fn has_pending_triggering_inputs(&self) -> bool {
        self.inner.has_pending_triggering_inputs()
    }
    fn visit_channel_names(&self, visit: &mut dyn FnMut(&str)) {
        self.inner.visit_channel_names(visit);
    }
    fn update_inputs(&mut self) {
        self.inner.update_inputs();
    }
    fn required_inputs_available(&self) -> bool {
        self.inner.required_inputs_available()
    }
    fn required_inputs_ready(&self) -> bool {
        self.counters
            .prepare_attempts
            .fetch_add(1, Ordering::Relaxed);
        self.inner.required_inputs_ready()
    }
    fn required_input_count(&self) -> Option<usize> {
        self.inner.required_input_count()
    }
    fn visit_readiness_snapshots(&self, visit: &mut dyn FnMut(callback::ReadinessSnapshot<'_>)) {
        self.inner.visit_readiness_snapshots(visit);
    }
    fn run(&mut self, context: &Context) -> Result<(), LoanError> {
        self.counters.executions.fetch_add(1, Ordering::Relaxed);
        self.inner.run(context)
    }
    fn finish_inputs(&mut self) {
        self.inner.finish_inputs();
    }
    fn flush_outputs(&mut self, timestamp: FrameworkTime) {
        self.inner.flush_outputs(timestamp);
    }
    fn discard_outputs(&mut self) {
        self.inner.discard_outputs();
    }
}

struct Probed<C> {
    inner: C,
    counters: Arc<Counters>,
}

impl<C: CallbackDefinition + 'static> CallbackDefinition for Probed<C> {
    fn register(
        self: Box<Self>,
        plan: &mut GraphPlan,
        overrides: &ChannelOverrides,
    ) -> Result<CallbackBinding, BuildError> {
        let binding = Box::new(self.inner).register(plan, overrides)?;
        let counters = self.counters;
        Ok(Box::new(move |bindings| {
            let inner = binding(bindings)?;
            Ok(Box::new(ProbeCallback { inner, counters }))
        }))
    }
}

fn run_cycles(fan_in: usize, burst: usize, spaced_arrivals: bool, iters: u64) -> Duration {
    let channel_names: Vec<_> = (0..fan_in).map(|i| format!("in_{i}")).collect();
    let (completed_tx, completed_rx) = channel::unbounded();
    let counters = Arc::new(Counters::default());

    let mut plan = GraphPlan::default();
    let mut registration = CallbackRegistration::new(
        "fan_in",
        Probed {
            inner: FanIn {
                completed: completed_tx,
            },
            counters: counters.clone(),
        },
        CallbackSchedule::input_triggered().with_execution_duration(Duration::ZERO),
    );
    registration.input_channels("inputs", channel_names.iter().map(String::as_str));
    registration.register(&mut plan).unwrap();

    let publisher_keys: Vec<_> = channel_names
        .iter()
        .map(|name| plan.native::<u64>(name).unwrap().publisher(1))
        .collect();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut sources: Vec<_> = channel_names
        .iter()
        .zip(&publisher_keys)
        .map(|(name, key)| {
            bindings
                .native::<u64>(name)
                .unwrap()
                .take_publisher(key)
                .unwrap()
        })
        .collect();
    let graph = storage.build_with(&bindings).unwrap();
    let executor = LiveExecutor::new_multi_pool_with_time(
        ThreadPoolConfigList::try_from([1]).unwrap(),
        graph,
        FixedClock,
    )
    .unwrap();

    let observed = counters.clone();
    executor
        .run_with(move |_| {
            let now = FrameworkTime::from_nanos(1);
            let mut value = 0_u64;
            let start = Instant::now();
            for _ in 0..iters {
                for _ in 0..burst {
                    value = value.wrapping_add(1);
                    sources[0].publish(value).unwrap();
                    sources[0].flush(now);
                    std::thread::yield_now();
                }
                let start_index = usize::from(burst > 0);
                for (offset, source) in sources[start_index..].iter_mut().enumerate() {
                    value = value.wrapping_add(1);
                    source.publish(value).unwrap();
                    source.flush(now);
                    if spaced_arrivals && start_index + offset + 1 < fan_in {
                        std::thread::yield_now();
                    }
                }
                completed_rx
                    .recv_timeout(Duration::from_secs(20))
                    .expect("callback did not complete");
            }
            let elapsed = start.elapsed();
            black_box((
                observed.prepare_attempts.load(Ordering::Relaxed),
                observed.executions.load(Ordering::Relaxed),
            ));
            elapsed
        })
        .unwrap()
}

fn bench(c: &mut Criterion) {
    for fan_in in [1, 2, 4, 8, 16, 32] {
        let mut arrivals = c.benchmark_group("readiness/fan_in_arrivals");
        arrivals
            .sample_size(20)
            .measurement_time(Duration::from_secs(2));
        arrivals.bench_function(BenchmarkId::from_parameter(fan_in), |b| {
            b.iter_custom(|iters| run_cycles(fan_in, 0, false, iters));
        });
        arrivals.finish();
    }
    for fan_in in [2, 4, 8, 16, 32] {
        let mut spaced = c.benchmark_group("readiness/fan_in_spaced_arrivals");
        spaced
            .sample_size(20)
            .measurement_time(Duration::from_secs(2));
        spaced.bench_function(BenchmarkId::from_parameter(fan_in), |b| {
            b.iter_custom(|iters| run_cycles(fan_in, 0, true, iters));
        });
        spaced.finish();
    }
    for fan_in in [2, 4, 8, 16, 32] {
        let mut burst = c.benchmark_group("readiness/incomplete_burst");
        burst
            .sample_size(20)
            .measurement_time(Duration::from_secs(2));
        burst.bench_function(BenchmarkId::from_parameter(fan_in), |b| {
            b.iter_custom(|iters| run_cycles(fan_in, 64, false, iters));
        });
        burst.finish();
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
