use std::time::Duration;

use callback::callback;
use callback_graph::{ApplicationBuilder, CallbackSchedule};

struct DefaultSchedule;

#[callback]
impl DefaultSchedule {
    fn run(&self) {}
}

struct OnStart;

#[callback(schedule = CallbackSchedule::on_start())]
impl OnStart {
    fn run(&self) {}
}

struct ExplicitDuration;

#[callback(
    schedule = CallbackSchedule::on_start(),
    execution_duration = Duration::from_millis(10)
)]
impl ExplicitDuration {
    fn run(&self) {}
}

struct Periodic;

#[callback(schedule = CallbackSchedule::periodic(Duration::from_millis(5)))]
impl Periodic {
    fn run(&self) {}
}

struct DurationOnly;

#[callback(execution_duration = Duration::from_millis(7))]
impl DurationOnly {
    fn run(&self) {}
}

struct ExpressionDurationPreserved;

#[callback(schedule = CallbackSchedule::on_start().with_execution_duration(Duration::from_millis(3)))]
impl ExpressionDurationPreserved {
    fn run(&self) {}
}

struct DynamicExpressionDuration;

#[callback(schedule = CallbackSchedule::on_start().with_execution_duration_callback(|| Duration::from_millis(4)))]
impl DynamicExpressionDuration {
    fn run(&self) {}
}

fn schedule_of(callback: impl callback_graph::CallbackDefinition + 'static) -> CallbackSchedule {
    let mut app = ApplicationBuilder::new();
    app.add_callback("callback", callback);
    let storage = app.plan().unwrap().allocate().unwrap();
    let graph = storage.build().unwrap();
    graph
        .into_parts()
        .callbacks
        .into_iter()
        .next()
        .unwrap()
        .schedule
}

#[test]
fn attribute_schedules_configure_defaults_and_overrides() {
    let default = schedule_of(DefaultSchedule);
    assert!(!default.run_on_start);
    assert!(default.period.is_none());
    assert_eq!(default.execution_duration, Some(Duration::ZERO));

    let on_start = schedule_of(OnStart);
    assert!(on_start.run_on_start);
    assert!(on_start.period.is_none());
    assert_eq!(on_start.execution_duration, Some(Duration::ZERO));

    let explicit = schedule_of(ExplicitDuration);
    assert!(explicit.run_on_start);
    assert_eq!(explicit.execution_duration, Some(Duration::from_millis(10)));

    let periodic = schedule_of(Periodic);
    assert!(periodic.run_on_start);
    assert_eq!(periodic.period, Some(Duration::from_millis(5)));
    assert_eq!(periodic.execution_duration, Some(Duration::ZERO));

    let duration_only = schedule_of(DurationOnly);
    assert!(!duration_only.run_on_start);
    assert_eq!(
        duration_only.execution_duration,
        Some(Duration::from_millis(7))
    );

    let preserved = schedule_of(ExpressionDurationPreserved);
    assert!(preserved.run_on_start);
    assert_eq!(preserved.execution_duration, Some(Duration::from_millis(3)));

    let dynamic = schedule_of(DynamicExpressionDuration);
    assert!(dynamic.execution_duration.is_none());
    assert!(dynamic.execution_duration_callback.is_some());
    assert_eq!(dynamic.duration(), Ok(Duration::from_millis(4)));
}

#[test]
fn builder_overrides_schedule() {
    let mut app = ApplicationBuilder::new();
    app.add_callback("callback", DefaultSchedule).schedule(
        CallbackSchedule::periodic(Duration::from_millis(9))
            .with_execution_duration(Duration::from_millis(2)),
    );
    let storage = app.plan().unwrap().allocate().unwrap();
    let graph = storage.build().unwrap();
    let schedule = &graph.into_parts().callbacks[0].schedule;
    assert!(schedule.run_on_start);
    assert_eq!(schedule.period, Some(Duration::from_millis(9)));
    assert_eq!(schedule.execution_duration, Some(Duration::from_millis(2)));
}
