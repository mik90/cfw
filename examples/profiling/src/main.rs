use std::fmt::Write as _;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use arrayvec::ArrayString;
use callback::input::RequiredInput;
use callback::output::OutputDefault;
use callback_graph::{ApplicationBuilder, CallbackSchedule, ThreadPoolConfig};
use callback_macros::callback;
use clap::Parser;
use live_executor::LiveExecutor;
use signal_hook::consts::{SIGINT, SIGTERM};

const FIZZ_BUZZ_STRING_CHANNEL: &str = "fizz_buzz_string";

type FizzBuzzString = ArrayString<32>;

struct IncrementingIntegerPublisher {
    value: u64,
}

#[callback]
impl IncrementingIntegerPublisher {
    fn run(&mut self, mut output: OutputDefault<u64>) {
        *output = self.value;
        self.value = self.value.wrapping_add(1);
        output.send();
    }
}

struct FizzBuzzCalculator;

#[callback]
impl FizzBuzzCalculator {
    fn run(
        &mut self,
        #[cfw(trigger = true)] integer: RequiredInput<u64>,
        #[cfw(channel = FIZZ_BUZZ_STRING_CHANNEL)] mut fizz_buzz_string: OutputDefault<
            FizzBuzzString,
        >,
    ) {
        let n = *integer;
        let is_fizz = n.is_multiple_of(3);
        let is_buzz = n.is_multiple_of(5);

        if is_fizz && is_buzz {
            *fizz_buzz_string = FizzBuzzString::from("FizzBuzz").expect("FizzBuzz fits");
        } else if is_fizz {
            *fizz_buzz_string = FizzBuzzString::from("Fizz").expect("Fizz fits");
        } else if is_buzz {
            *fizz_buzz_string = FizzBuzzString::from("Buzz").expect("Buzz fits");
        } else {
            write_u64_truncated(&mut fizz_buzz_string, n);
        }
        fizz_buzz_string.send();
    }
}

fn decimal_digits(n: u64) -> u32 {
    n.checked_ilog10().unwrap_or(0) + 1
}

fn write_u64_truncated(buf: &mut FizzBuzzString, n: u64) {
    if write!(buf, "{n}").is_ok() {
        return;
    }
    let keep = buf.capacity().saturating_sub("...".len()).max(1);
    let mut remaining = n;
    while decimal_digits(remaining) > keep as u32 {
        remaining /= 10;
    }
    buf.clear();
    write!(buf, "{remaining}").expect("truncated number fits");
    buf.push_str("...");
}

struct StringCollector {
    counter: Arc<AtomicU64>,
}

#[callback]
impl StringCollector {
    fn run(
        &self,
        #[cfw(channel = FIZZ_BUZZ_STRING_CHANNEL, trigger = true)] string: RequiredInput<
            FizzBuzzString,
        >,
    ) {
        self.counter
            .fetch_add(string.len() as u64, Ordering::Relaxed);
    }
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct CliArgs {
    /// Publisher execution period in microseconds. Lower is more stressful.
    #[arg(long, default_value_t = NonZeroU64::new(100).unwrap())]
    period_us: NonZeroU64,

    /// Number of independent integer-publisher -> fizz-buzz chains, all
    /// feeding a single string collector. More chains means more scheduling.
    #[arg(long, default_value_t = 1)]
    sets: usize,

    /// Number of worker threads in the pool.
    #[arg(long, default_value_t = NonZeroUsize::new(2).unwrap())]
    threads: NonZeroUsize,

    /// Auto-stop the executor after this many seconds.
    #[arg(long, default_value_t = 15)]
    duration_secs: u64,

    /// Print the callback graph and exit without running.
    #[arg(long)]
    print: bool,
}

fn main() {
    let term = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGTERM, Arc::clone(&term))
        .expect("Could not register signal hook");
    signal_hook::flag::register(SIGINT, Arc::clone(&term)).expect("Could not register signal hook");

    let args = CliArgs::parse();
    let counter = Arc::new(AtomicU64::new(0));
    let period = Duration::from_micros(args.period_us.get());

    let mut app = ApplicationBuilder::new();
    for set in 0..args.sets {
        let integer_channel = format!("integer_{set}");
        app.add_callback(
            format!("producer_{set}"),
            IncrementingIntegerPublisher { value: 0 },
            CallbackSchedule::periodic(period),
        )
        .output_channel("output", &integer_channel);
        app.add_callback(
            format!("calculator_{set}"),
            FizzBuzzCalculator,
            CallbackSchedule::input_triggered(),
        )
        .input_channel("integer", integer_channel);
    }
    app.add_callback(
        "collector",
        StringCollector {
            counter: counter.clone(),
        },
        CallbackSchedule::input_triggered(),
    );
    let storage = app.allocate().expect("allocate profiling graph");
    let graph = storage.build().expect("build profiling graph");

    if args.print {
        for node in graph.into_parts().callbacks {
            println!("{}: {:?}", node.name, node.schedule);
        }
        return;
    }

    let pool = ThreadPoolConfig::from(args.threads);
    let executor = LiveExecutor::new(pool, graph).expect("construct executor");
    let timed_out = executor
        .run_with(|stop| {
            let deadline = std::time::Instant::now() + Duration::from_secs(args.duration_secs);
            loop {
                if term.load(Ordering::Relaxed) || stop.is_stopped() {
                    break false;
                }
                if std::time::Instant::now() >= deadline {
                    break true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
        .expect("run profiling graph");

    if timed_out {
        println!("Auto-stopped after {} seconds", args.duration_secs);
    } else {
        println!("Received stop signal, stopping threads");
    }

    println!(
        "Collected {} fizz-buzz string bytes",
        counter.load(Ordering::Relaxed)
    );
}
