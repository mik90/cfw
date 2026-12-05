//! Two cfw graphs connected by an iceoryx2 integer channel.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use callback::input::{InputSpan, OptionalInput, RequiredInput};
use callback::iox2::{Iox2Event, Iox2OptionalInput, Iox2Output};
use callback::output::OutputDefault;
use callback_graph::{ApplicationBuilder, BuiltGraph, CallbackSchedule};
use callback_macros::callback;

const RESULT_CHANNEL: &str = "fizz_buzz_result";
const METRICS_CHANNEL: &str = "fizz_buzz_metrics";

pub const PUBLISH_PERIOD: Duration = Duration::from_millis(200);

pub struct Fizzer {
    next: u64,
    count: usize,
    published: Arc<AtomicUsize>,
    last_sent_at: Option<Instant>,
}

#[callback]
impl Fizzer {
    fn run(
        &mut self,
        acknowledgment: Iox2OptionalInput<u64>,
        _event: Iox2Event,
        mut integer: Iox2Output<u64>,
    ) {
        if self.published.load(Ordering::Relaxed) == self.count {
            return;
        }
        if self.next > 1 && acknowledgment.value().copied() != Some(self.next - 1) {
            return;
        }
        // Acknowledgments also wake this callback, so the periodic schedule
        // alone does not limit how quickly consecutive integers are sent.
        if self
            .last_sent_at
            .is_some_and(|last_sent_at| last_sent_at.elapsed() < PUBLISH_PERIOD)
        {
            return;
        }
        *integer = self.next;
        self.last_sent_at = Some(Instant::now());
        self.next += 1;
        integer.send();
        self.published.fetch_add(1, Ordering::Release);
    }
}

pub struct Calculator {
    last_value: u64,
}

#[callback]
impl Calculator {
    fn run(
        &mut self,
        integer: Iox2OptionalInput<u64>,
        _event: Iox2Event,
        #[channel(RESULT_CHANNEL)] mut result: OutputDefault<String>,
        mut acknowledgment: Iox2Output<u64>,
    ) {
        let Some(&value) = integer.value() else {
            return;
        };
        if value <= self.last_value {
            return;
        }
        self.last_value = value;
        *result = fizz_buzz(value);
        result.send();
        *acknowledgment = value;
        acknowledgment.send();
    }
}

pub fn fizz_buzz(value: u64) -> String {
    match (value.is_multiple_of(3), value.is_multiple_of(5)) {
        (true, true) => "FizzBuzz".into(),
        (true, false) => "Fizz".into(),
        (false, true) => "Buzz".into(),
        (false, false) => value.to_string(),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub fizz: usize,
    pub buzz: usize,
    pub fizz_buzz: usize,
    pub numbers: usize,
}

impl Metrics {
    pub fn total(self) -> usize {
        self.fizz + self.buzz + self.fizz_buzz + self.numbers
    }

    fn record(&mut self, result: &str) {
        match result {
            "FizzBuzz" => self.fizz_buzz += 1,
            "Fizz" => self.fizz += 1,
            "Buzz" => self.buzz += 1,
            _ => self.numbers += 1,
        }
    }
}

pub struct MetricsRecorder {
    metrics: Metrics,
}

#[callback]
impl MetricsRecorder {
    fn run(
        &mut self,
        #[channel(RESULT_CHANNEL)]
        #[capacity(4)]
        #[trigger(true)]
        mut results: InputSpan<String>,
        #[channel(METRICS_CHANNEL)] mut snapshot: OutputDefault<Metrics>,
    ) {
        let mut changed = false;
        for result in results.drain() {
            self.metrics.record(&result.message);
            changed = true;
        }
        if changed {
            *snapshot = self.metrics;
            snapshot.send();
        }
    }
}

pub struct MetricsSummary {
    count: usize,
    complete: Arc<AtomicBool>,
}

#[callback]
impl MetricsSummary {
    fn run(
        &self,
        #[channel(METRICS_CHANNEL)]
        #[trigger(true)]
        metrics: RequiredInput<Metrics>,
    ) {
        if metrics.total() == self.count && !self.complete.load(Ordering::Relaxed) {
            println!(
                "Total: {} (fizz={}, buzz={}, fizzbuzz={}, numbers={})",
                metrics.total(),
                metrics.fizz,
                metrics.buzz,
                metrics.fizz_buzz,
                metrics.numbers
            );
            self.complete.store(true, Ordering::Release);
        }
    }
}

pub struct Printer {
    printed: Arc<AtomicUsize>,
}

#[callback]
impl Printer {
    fn run(
        &mut self,
        #[trigger(true)]
        #[channel(RESULT_CHANNEL)]
        mut result: RequiredInput<String>,
        #[trigger(true)]
        #[channel(METRICS_CHANNEL)]
        metrics: OptionalInput<Metrics>,
    ) {
        if let Some(metrics) = metrics.value() {
            println!(
                "{} (fizz={}, buzz={}, fizzbuzz={}, numbers={})",
                *result, metrics.fizz, metrics.buzz, metrics.fizz_buzz, metrics.numbers
            );
        } else {
            println!("{}", *result);
        }
        self.printed.fetch_add(1, Ordering::Release);
        result.clear();
    }
}

pub fn with_fizzer_graph<R>(
    channel: &str,
    count: usize,
    published: Arc<AtomicUsize>,
    run: impl for<'graph_storage> FnOnce(BuiltGraph<'graph_storage>) -> R,
) -> Result<R, Box<dyn std::error::Error>> {
    let acknowledgment = format!("{channel}_ack");
    let mut app = ApplicationBuilder::new();
    app.add_callback(
        "fizzer",
        Fizzer {
            next: 1,
            count,
            published,
            last_sent_at: None,
        },
        CallbackSchedule::periodic(PUBLISH_PERIOD),
    )
    .input_channel("acknowledgment", &acknowledgment)
    .input_channel("_event", &acknowledgment)
    .output_channel("integer", channel);
    let storage = app.allocate()?;
    Ok(run(storage.build()?))
}

pub fn with_buzzer_graph<R>(
    channel: &str,
    count: usize,
    complete: Arc<AtomicBool>,
    printed: Arc<AtomicUsize>,
    run: impl for<'graph_storage> FnOnce(BuiltGraph<'graph_storage>) -> R,
) -> Result<R, Box<dyn std::error::Error>> {
    let acknowledgment = format!("{channel}_ack");
    let mut app = ApplicationBuilder::new();
    // Calculator has no periodic fallback: IPC notifications drive execution.
    app.add_callback(
        "calculator",
        Calculator { last_value: 0 },
        CallbackSchedule::input_triggered(),
    )
    .input_channel("integer", channel)
    .input_channel("_event", channel)
    .output_channel("acknowledgment", acknowledgment);
    app.add_callback(
        "metrics",
        MetricsRecorder {
            metrics: Metrics::default(),
        },
        CallbackSchedule::input_triggered(),
    );
    app.add_callback(
        "summary",
        MetricsSummary { count, complete },
        CallbackSchedule::input_triggered(),
    );
    app.add_callback(
        "printer",
        Printer { printed },
        CallbackSchedule::input_triggered(),
    );
    let storage = app.allocate()?;
    Ok(run(storage.build()?))
}
