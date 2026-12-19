use std::cell::Cell;
use std::sync::{Arc, Mutex};

use callback::{CallbackInjection, CallbackName, Context};
use callback_graph::{ApplicationBuilder, CallbackDefinition, CallbackSchedule};
use callback_macros::callback;
use testing::UnitTestExecutor;

static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

thread_local! {
    static CURRENT_CALLBACK: Cell<Option<Arc<CallbackName>>> = const { Cell::new(None) };
}

fn record(event: impl Into<String>) {
    EVENTS.lock().unwrap().push(event.into());
}

fn events() -> Vec<String> {
    let mut events = EVENTS.lock().unwrap();
    let result = events.clone();
    events.clear();
    result
}

fn current_callback_name() -> String {
    CURRENT_CALLBACK.with(|current| {
        let value = current.take();
        let name = value
            .as_ref()
            .map(|name| name.as_str().to_owned())
            .unwrap_or_else(|| "none".to_owned());
        current.set(value);
        name
    })
}

struct LogGuard {
    label: &'static str,
    previous: Option<Arc<CallbackName>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        record(format!("drop:{}:{}", self.label, current_callback_name()));
        CURRENT_CALLBACK.with(|current| current.set(self.previous.take()));
    }
}

fn enter_guard(label: &'static str, context: &Context<'_>) -> LogGuard {
    let name = Arc::clone(context.callback_name_shared());
    record(format!("enter:{label}:{}", name.as_str()));
    let previous = CURRENT_CALLBACK.with(|current| current.replace(Some(name)));
    LogGuard { label, previous }
}

struct First;
impl CallbackInjection for First {
    type Guard<'context> = LogGuard;

    fn enter<'context>(context: &'context Context<'_>) -> Self::Guard<'context> {
        enter_guard("first", context)
    }
}

struct Second;
impl CallbackInjection for Second {
    type Guard<'context> = LogGuard;

    fn enter<'context>(context: &'context Context<'_>) -> Self::Guard<'context> {
        enter_guard("second", context)
    }
}

struct OrderedProbe;

#[callback(
    schedule = CallbackSchedule::on_start(),
    inject = First,
    inject = Second
)]
impl OrderedProbe {
    fn run(&self) {
        record(format!("run:{}", current_callback_name()));
    }
}

struct PanicProbe;

#[callback(schedule = CallbackSchedule::on_start(), inject = First)]
impl PanicProbe {
    fn run(&self) {
        record(format!("run:{}", current_callback_name()));
        panic!("injected guard panic");
    }
}

fn run_callback(
    name: &str,
    callback: impl CallbackDefinition + 'static,
) -> Result<Vec<testing::StepResult>, testing::StepError> {
    let mut app = ApplicationBuilder::new();
    app.add_callback(name, callback);
    let storage = app.plan().unwrap().allocate().unwrap();
    let graph = storage.build().unwrap();
    let mut executor = UnitTestExecutor::new_with_graph(graph, Default::default());
    executor.run_until_idle(8)
}

#[test]
fn injected_guards_wrap_run_with_registered_name_and_drop_on_panic() {
    events();
    run_callback("ordered_probe", OrderedProbe).unwrap();
    assert_eq!(
        events(),
        [
            "enter:first:ordered_probe",
            "enter:second:ordered_probe",
            "run:ordered_probe",
            "drop:second:ordered_probe",
            "drop:first:ordered_probe",
        ]
    );
    CURRENT_CALLBACK.with(|current| assert!(current.take().is_none()));

    events();
    let result = run_callback("panic_probe", PanicProbe);
    assert!(result.is_err());
    assert_eq!(
        events(),
        [
            "enter:first:panic_probe",
            "run:panic_probe",
            "drop:first:panic_probe",
        ]
    );
    CURRENT_CALLBACK.with(|current| assert!(current.take().is_none()));
}
