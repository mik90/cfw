use clap::{Parser, Subcommand};
use exact_replay_executor::{DivergencePolicy, ExactReplayConfig};
use fizz_buzz_application::{BuildError, with_exact_replay, with_recording, with_replay_graph};
use live_replay_executor::{LiveReplayConfig, LiveReplayExecutor};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Parser, Debug)]
struct Cli {
    /// Print graph and exit
    #[arg(long, global = true)]
    print: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run against real time, logging to disk
    Live(LiveArgs),
    /// Replay a recorded log in real time
    LiveReplay(LiveReplayArgs),
    /// Replay a recorded log deterministically
    ExactReplay(ExactReplayArgs),
    /// Record a bounded simulated run
    RecordSimulation(RecordSimulationArgs),
}

#[derive(Parser, Debug)]
struct LiveArgs {
    /// Path to write logs
    #[arg(short, long)]
    log_path: PathBuf,
    /// Reproduce integers during exact replay instead of recording their payloads.
    #[arg(long)]
    no_log_integer: bool,
    /// Stop after this many collected strings; otherwise run until interrupted.
    #[arg(long)]
    count: Option<usize>,
}

#[derive(Parser, Debug)]
struct LiveReplayArgs {
    /// Path to read log from
    #[arg(short, long)]
    log_path: PathBuf,
    /// Replay speed multiplier relative to realtime.
    #[arg(short, long, default_value_t = 1.0)]
    speed: f64,
    /// Replay recorded strings directly (also supports logs with unlogged integers).
    #[arg(long)]
    strings_only: bool,
}

#[derive(Parser, Debug)]
struct ExactReplayArgs {
    /// Path to examples/fizz_buzz_application/resources/fizz-buzz-log-integer-unlogged.ndjson
    #[arg(short, long)]
    log_path: PathBuf,
    /// Whether to keep trying to run if divergence occurs
    #[arg(long, default_value_t = false)]
    best_effort: bool,
}

#[derive(Parser, Debug)]
struct RecordSimulationArgs {
    /// Path to write logs
    #[arg(short, long)]
    log_path: PathBuf,
    /// Stop after this many collected strings
    #[arg(long, default_value_t = 16)]
    count: usize,
    /// Reproduce integers during exact replay instead of recording their payloads.
    #[arg(long)]
    no_log_integer: bool,
}

fn main() -> Result<(), BuildError> {
    let cli = Cli::parse();
    if cli.print {
        match cli.command {
            Command::Live(_) | Command::RecordSimulation(_) => {
                fizz_buzz_application::print_graph(false, false)
            }
            Command::LiveReplay(args) => {
                fizz_buzz_application::print_graph(args.strings_only, true)
            }
            Command::ExactReplay(_) => fizz_buzz_application::print_graph(false, false),
        }
        return Ok(());
    }
    // record_simulation is bounded by its count and should stay interruptible
    // by default, so only the polling commands get a cooperative stop flag.
    let term = Arc::new(AtomicBool::new(false));
    if !matches!(cli.command, Command::RecordSimulation(_)) {
        signal_hook::flag::register(signal_hook::consts::SIGTERM, term.clone())?;
        signal_hook::flag::register(signal_hook::consts::SIGINT, term.clone())?;
    }
    match cli.command {
        Command::Live(args) => run_live(args, &term),
        Command::LiveReplay(args) => run_live_replay(args, &term),
        Command::ExactReplay(args) => run_exact_replay(args, &term),
        Command::RecordSimulation(args) => run_record_simulation(args),
    }
}

fn run_live(args: LiveArgs, term: &AtomicBool) -> Result<(), BuildError> {
    with_recording(
        &args.log_path,
        !args.no_log_integer,
        |graph, mut session, collected| {
            live_executor::LiveExecutor::new(
                callback_graph::ThreadPoolConfig::try_from(2).unwrap(),
                graph,
            )?
            .run_with(|stop| -> Result<(), BuildError> {
                while !term.load(Ordering::Relaxed)
                    && !stop.is_stopped()
                    && !args.count.is_some_and(|count| collected.len() >= count)
                {
                    session.flush()?;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(())
            })??;
            session.finish()?;
            for value in collected.stored_strings() {
                println!("{value}");
            }
            Ok(())
        },
    )
}

fn run_live_replay(args: LiveReplayArgs, term: &AtomicBool) -> Result<(), BuildError> {
    with_replay_graph(args.strings_only, |graph, sources, collected| {
        let reader = logging::SortedLogStreamReader::from_path(&args.log_path, 1024)?;
        let selected = if args.strings_only {
            test_callbacks::FIZZ_BUZZ_STRING_CHANNEL
        } else {
            test_callbacks::INTEGER_CHANNEL
        };
        if !reader
            .channel_names()
            .iter()
            .any(|channel| channel == selected)
        {
            return Err(format!(
                "log has no '{selected}' payloads; select a recorded source channel"
            )
            .into());
        }
        let executor = LiveReplayExecutor::new(
            graph,
            reader,
            sources,
            LiveReplayConfig {
                speed: args.speed,
                denylist: fizz_buzz_application::replay_denylist(args.strings_only),
                ..Default::default()
            },
        )?;
        let (_, completion) = executor.run_with(|control| {
            while !control.is_stopped() && !term.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
        })?;
        for value in collected.stored_strings() {
            println!("{value}");
        }
        println!("{completion:?}");
        Ok(())
    })
}

fn run_exact_replay(args: ExactReplayArgs, term: &AtomicBool) -> Result<(), BuildError> {
    with_exact_replay(
        &args.log_path,
        ExactReplayConfig {
            divergence_policy: if args.best_effort {
                DivergencePolicy::BestEffort
            } else {
                DivergencePolicy::Strict
            },
            ..Default::default()
        },
        |mut executor, collected| {
            while !term.load(Ordering::Relaxed) && executor.step()?.is_some() {}
            println!("{:#?}", executor.replay_report());
            println!("Collected {} strings", collected.len());
            Ok(())
        },
    )
}

fn run_record_simulation(args: RecordSimulationArgs) -> Result<(), BuildError> {
    let values =
        fizz_buzz_application::record_simulation(&args.log_path, !args.no_log_integer, args.count)?;
    println!("Recorded {} strings", values.len());
    Ok(())
}
