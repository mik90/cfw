use std::{
    num::NonZeroUsize,
    path::Path,
    thread::{self, sleep},
    time::Duration,
};

use callback::{Output, RequiredInput};
use callback_graph::{ApplicationBuilder, CallbackSchedule, ThreadPoolConfig};
use callback_macros::callback;
use live_executor::{LiveExecutor, StopSignal};

const CONFIG_CHANNEL: &str = "config";
const TASK_CHANNEL: &str = "configured_task";

#[derive(serde::Deserialize, serde::Serialize, Clone)]
struct MyConfig {
    value: u8,
}

struct MyTask {
    config: MyConfig,
}

impl MyTask {
    pub fn new(config: &MyConfig) -> Self {
        Self {
            config: config.clone(),
        }
    }
}

#[derive(Default)]
struct ConfigLoader {}

#[callback]
impl ConfigLoader {
    fn run(&self, #[channel(CONFIG_CHANNEL)] config_output: Output<MyConfig>) {
        let config_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/my_config.json");

        // It's possible to just panic, assuming that we only run this at startup.
        // That would be the easiset way to do error handlng.
        // It's also possible to have error channels for configuration if things need to be
        // handled more programatically at runtime.
        //
        // We can avoid file and parsing issues by instead having a Config task that has configuration
        // hardcoded and published over a channel for another callback to use.
        // It's always possible to just hardcode config in a task but that kind of ruins the point of configuration
        // at all.
        let file = std::fs::File::open(&config_path).unwrap_or_else(|e| {
            panic!(
                "Could not open file at {} because: {}",
                config_path.to_string_lossy(),
                e
            )
        });

        let reader = std::io::BufReader::new(file);

        let parsed_config: MyConfig = serde_json::from_reader(reader).unwrap_or_else(|e| {
            panic!(
                "Could not parse config from {} because: {}",
                config_path.to_string_lossy(),
                e
            )
        });

        println!(
            "Loaded configuration from {}",
            config_path.to_string_lossy()
        );
        config_output.write(parsed_config).send();
    }

    fn schedule() -> CallbackSchedule {
        // Modelling config load executiond uration isn't really that important, but we do need
        // to configure it.
        CallbackSchedule::on_start().with_execution_duration(Duration::from_millis(10))
    }
}

#[derive(Default)]
struct RuntimeTaskConfigurator {}

#[callback]
impl RuntimeTaskConfigurator {
    fn run(
        &self,
        #[channel(CONFIG_CHANNEL)]
        #[trigger(true)]
        config: RequiredInput<MyConfig>,
        #[channel(TASK_CHANNEL)] task: Output<MyTask>,
    ) {
        let configured_task = MyTask::new(config.value());
        println!(
            "Configured task with value '{}'",
            configured_task.config.value
        );
        task.write(configured_task).send();
    }

    fn schedule() -> CallbackSchedule {
        CallbackSchedule::input_triggered().with_execution_duration(Duration::from_millis(10))
    }
}

struct ExecutorStopper {
    stop_signal: StopSignal,
}

#[callback]
impl ExecutorStopper {
    fn run(
        &self,
        #[channel(TASK_CHANNEL)]
        #[trigger(true)]
        _task: RequiredInput<MyTask>,
    ) {
        self.stop_signal.request_stop();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut application_builder = ApplicationBuilder::new();
    application_builder.add_callback(
        "ConfigLoader",
        // It's possible to change the config path by
        // - Exposing args on construction
        // - Changing the callback across different graphs, each with hardcoded path
        // - Expecting config to be at a certain path via symlink, and only resolving at runtime
        ConfigLoader::default(),
        ConfigLoader::schedule(),
    );
    application_builder.add_callback(
        "TaskConfigurator",
        RuntimeTaskConfigurator::default(),
        RuntimeTaskConfigurator::schedule(),
    );

    let storage = application_builder.allocate()?;
    let (graph, _) = storage.bind_and_build()?;

    const THREAD_COUNT: NonZeroUsize = NonZeroUsize::new(1).unwrap();

    let executor = LiveExecutor::new(ThreadPoolConfig::new(THREAD_COUNT), graph)?;
    let stop_signal = executor.stop_signal();
    Ok(thread::scope(|s| {
        s.spawn(|| {
            // TODO expose some stopping interface to callbacks
            sleep(Duration::from_secs(1));
            println!("Stopping executor");
            stop_signal.request_stop();
        });
        executor.run()
    })?)
}
