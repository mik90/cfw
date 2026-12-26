use exact_replay_executor::ExactReplayConfig;
use fizz_buzz_application::{
    record_simulation, replay_denylist, with_exact_replay, with_exact_replay_log, with_replay_graph,
};
use logging::LogFileFormat;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(unlogged: bool) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join(if unlogged {
            "fizz-buzz-log-integer-unlogged.ndjson"
        } else {
            "fizz-buzz-log.ndjson"
        })
}
fn expected() -> Vec<String> {
    (0..16).map(test_callbacks::fizz_buzz).collect()
}

#[test]
fn exact_replays_both_fixtures() {
    for unlogged in [false, true] {
        let bytes = if unlogged {
            include_bytes!("../resources/fizz-buzz-log-integer-unlogged.ndjson").as_slice()
        } else {
            include_bytes!("../resources/fizz-buzz-log.ndjson").as_slice()
        };
        let reader = logging::log_file_json::JsonLogFileReader::from_reader(bytes).unwrap();
        let log = exact_replay_executor::ReplayLog::from_reader(&reader).unwrap();
        with_exact_replay_log(
            log,
            ExactReplayConfig::default(),
            |mut replay, collected| {
                let report = replay.run()?;
                assert!(report.is_exact(), "{report:?}");
                assert_eq!(report.consumed_executions(), 48);
                assert_eq!(collected.stored_strings(), expected());
                let integers = &report.channel_stats()["integer"];
                assert_eq!(integers.logged == 0, unlogged);
                assert_eq!(integers.reproduced > 0, unlogged);
                Ok(())
            },
        )
        .unwrap();
    }
}

#[test]
#[cfg_attr(miri, ignore = "sorted reader uses temporary filesystem merge files")]
fn simulated_replay_drains_both_fixtures() {
    for strings_only in [false, true] {
        with_replay_graph(strings_only, |graph, sources, collected| {
            let reader = logging::SortedLogStreamReader::from_path(&fixture(strings_only), 16)?;
            let mut replay = simulation_executor::LogSimulation::with_options(
                graph,
                reader,
                sources,
                simulation_executor::LogSimulationOptions {
                    denylist: replay_denylist(strings_only),
                    ..Default::default()
                },
            )?;
            replay.run_until_idle(128)?;
            assert!(replay.input_exhausted());
            assert_eq!(collected.stored_strings(), expected());
            Ok(())
        })
        .unwrap();
    }
}

#[test]
#[cfg_attr(miri, ignore = "wall-clock playback")]
fn live_replay_drains_both_fixtures() {
    for strings_only in [false, true] {
        with_replay_graph(strings_only, |graph, sources, collected| {
            let reader = logging::SortedLogStreamReader::from_path(&fixture(strings_only), 1024)?;
            let replay = live_replay_executor::LiveReplayExecutor::new(
                graph,
                reader,
                sources,
                live_replay_executor::LiveReplayConfig {
                    speed: 10.0,
                    denylist: replay_denylist(strings_only),
                    ..Default::default()
                },
            )?;
            let completion = replay.run()?;
            assert!(completion.input_exhausted && completion.drained);
            assert_eq!(collected.stored_strings(), expected());
            Ok(())
        })
        .unwrap();
    }
}

#[test]
#[cfg_attr(miri, ignore = "uses temporary files")]
fn recorded_simulation_with_logger_callback_exact_replays_in_both_formats() {
    for (format, extension) in [
        (LogFileFormat::Ndjson, "ndjson"),
        (LogFileFormat::Postcard, "postcard"),
    ] {
        let path = std::env::temp_dir().join(format!(
            "cfw_fizz_buzz_logger_{}_{}.{extension}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let expected: Vec<String> = (0..8).map(test_callbacks::fizz_buzz).collect();
        let values =
            record_simulation(&path, format, true, Duration::from_millis(100), 8, |_| {}).unwrap();
        assert_eq!(values, expected);

        let reader = logging::create_log_reader(&path).unwrap();
        let descriptor: callback::execution_log_schema::ExecutionDescriptor = reader
            .serializer()
            .deserialize(
                reader
                    .artifact(callback::execution_log_schema::EXECUTION_LOG_DESCRIPTOR_ARTIFACT)
                    .unwrap(),
            )
            .unwrap();
        assert!(
            descriptor
                .callbacks
                .iter()
                .any(|callback| logging::is_logging_callback(callback.name.as_str()))
        );
        assert!(
            descriptor
                .callbacks
                .iter()
                .any(|callback| !logging::is_logging_callback(callback.name.as_str()))
        );
        drop(reader);

        with_exact_replay(
            &path,
            format,
            ExactReplayConfig::default(),
            |mut replay, collected| {
                let report = replay.run()?;
                assert!(report.is_exact(), "{report:?}");
                assert_eq!(collected.stored_strings(), expected);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(values, expected);
        let _ = std::fs::remove_file(&path);
    }
}
