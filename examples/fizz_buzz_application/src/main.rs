use clap::{Args, Parser, Subcommand};
use exact_replay_executor::{DivergencePolicy, ExactReplayConfig};
use fizz_buzz_application::{BuildError, with_exact_replay, with_recording, with_replay_graph};
use live_replay_executor::{LiveReplayConfig, LiveReplayExecutor};
use std::{
    io::IsTerminal,
    num::{NonZeroU64, NonZeroUsize},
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
    /// Disable ANSI colors in snapshot output
    #[arg(long, global = true)]
    no_color: bool,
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

#[derive(Args, Debug, Clone, Copy, Default)]
struct SnapshotArgs {
    /// Do not include optional callback inputs in snapshots
    #[arg(long)]
    no_snapshot_optional_inputs: bool,
    /// Do not show callback input queue usage in snapshots
    #[arg(long)]
    no_snapshot_queue_usage: bool,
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
    /// Print combined live executor and callback snapshots every N milliseconds
    #[arg(long)]
    snapshot_period_ms: Option<NonZeroU64>,
    #[command(flatten)]
    snapshot: SnapshotArgs,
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
    /// Print combined live executor and callback snapshots every N milliseconds
    #[arg(long)]
    snapshot_period_ms: Option<NonZeroU64>,
    #[command(flatten)]
    snapshot: SnapshotArgs,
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
    /// Print simulation snapshots after every N steps
    #[arg(long)]
    snapshot_every_steps: Option<NonZeroUsize>,
    #[command(flatten)]
    snapshot: SnapshotArgs,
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
    let color = snapshot_color(
        cli.no_color,
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").is_some(),
    );
    match cli.command {
        Command::Live(args) => run_live(args, &term, color),
        Command::LiveReplay(args) => run_live_replay(args, &term, color),
        Command::ExactReplay(args) => run_exact_replay(args, &term),
        Command::RecordSimulation(args) => run_record_simulation(args, color),
    }
}

fn snapshot_color(no_color_flag: bool, stdout_is_terminal: bool, no_color_env: bool) -> bool {
    stdout_is_terminal && !no_color_flag && !no_color_env
}

fn live_snapshot_config(
    period_ms: Option<NonZeroU64>,
    args: SnapshotArgs,
    color: bool,
) -> Option<live_executor::LiveSnapshotConfig> {
    period_ms.map(|period| {
        live_executor::LiveSnapshotConfig::stdout(Duration::from_millis(period.get()))
            .include_optional_inputs(!args.no_snapshot_optional_inputs)
            .include_queue_usage(!args.no_snapshot_queue_usage)
            .color(color)
    })
}

fn run_live(args: LiveArgs, term: &AtomicBool, color: bool) -> Result<(), BuildError> {
    with_recording(
        &args.log_path,
        !args.no_log_integer,
        |graph, mut session, collected| {
            let executor = live_executor::LiveExecutor::new(
                callback_graph::ThreadPoolConfig::try_from(2).unwrap(),
                graph,
            )?;
            let executor = match live_snapshot_config(args.snapshot_period_ms, args.snapshot, color)
            {
                Some(snapshot) => executor.with_snapshot(snapshot)?,
                None => executor,
            };
            executor.run_with(|stop| -> Result<(), BuildError> {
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

fn run_live_replay(args: LiveReplayArgs, term: &AtomicBool, color: bool) -> Result<(), BuildError> {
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
                snapshot: live_snapshot_config(args.snapshot_period_ms, args.snapshot, color),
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

fn run_record_simulation(args: RecordSimulationArgs, color: bool) -> Result<(), BuildError> {
    let snapshot_every = args.snapshot_every_steps.map(NonZeroUsize::get);
    let include_optional_inputs = !args.snapshot.no_snapshot_optional_inputs;
    let include_queue_usage = !args.snapshot.no_snapshot_queue_usage;
    let mut step = 0;
    let values = fizz_buzz_application::record_simulation(
        &args.log_path,
        !args.no_log_integer,
        args.count,
        |simulation| {
            step += 1;
            if snapshot_every.is_some_and(|every| step % every == 0) {
                println!(
                    "{}",
                    simulation
                        .snapshot()
                        .include_optional_inputs(include_optional_inputs)
                        .include_queue_usage(include_queue_usage)
                        .color(color)
                );
            }
        },
    )?;
    println!("Recorded {} strings", values.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_only_interactive_output_without_override() {
        assert!(snapshot_color(false, true, false));
        assert!(!snapshot_color(false, false, false));
        assert!(!snapshot_color(true, true, false));
        assert!(!snapshot_color(false, true, true));
    }

    #[test]
    fn parses_live_snapshot_configuration() {
        let cli = Cli::try_parse_from([
            "fizz-buzz",
            "live",
            "--log-path",
            "fizz.ndjson",
            "--snapshot-period-ms",
            "250",
            "--no-snapshot-optional-inputs",
            "--no-snapshot-queue-usage",
            "--no-color",
        ])
        .unwrap();
        let Command::Live(args) = cli.command else {
            panic!("expected live command");
        };
        assert_eq!(args.snapshot_period_ms.unwrap().get(), 250);
        assert!(args.snapshot.no_snapshot_optional_inputs);
        assert!(args.snapshot.no_snapshot_queue_usage);
        assert!(cli.no_color);
    }

    #[test]
    fn parses_simulation_snapshot_configuration_and_rejects_zero() {
        let cli = Cli::try_parse_from([
            "fizz-buzz",
            "record-simulation",
            "--log-path",
            "fizz.ndjson",
            "--snapshot-every-steps",
            "3",
        ])
        .unwrap();
        let Command::RecordSimulation(args) = cli.command else {
            panic!("expected record-simulation command");
        };
        assert_eq!(args.snapshot_every_steps.unwrap().get(), 3);
        assert!(!args.snapshot.no_snapshot_optional_inputs);
        assert!(!args.snapshot.no_snapshot_queue_usage);

        assert!(
            Cli::try_parse_from([
                "fizz-buzz",
                "record-simulation",
                "--log-path",
                "fizz.ndjson",
                "--snapshot-every-steps",
                "0",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "fizz-buzz",
                "live",
                "--log-path",
                "fizz.ndjson",
                "--snapshot-period-ms",
                "0",
            ])
            .is_err()
        );
    }
}
