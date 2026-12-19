use callback::executor::{ExecutorStopToken, TimeSource};
use callback::foreign_input::{ForeignInputError, ForeignInputSource};
use callback_graph::GraphPlan;
use simulation_executor::{SimulationState, StepError};

struct NoopSource<'a> {
    _publisher: callback::ForeignInputPublisher<'a, u64>,
}

impl ForeignInputSource for NoopSource<'_> {
    fn name(&self) -> &str {
        "noop"
    }

    fn run(
        &mut self,
        _stop: &dyn ExecutorStopToken,
        _clock: &dyn TimeSource,
    ) -> Result<(), ForeignInputError> {
        Ok(())
    }
}

#[test]
fn simulation_rejects_live_foreign_sources() {
    let mut plan = GraphPlan::default();
    let key = plan.foreign_input::<u64>("wakeups", 4).unwrap();
    let storage = plan.allocate().unwrap();
    let (graph, bindings) = storage.bind_and_build().unwrap();
    let graph = graph
        .with_foreign_input_source(&bindings, move |b| {
            Ok(NoopSource {
                _publisher: b.foreign_input(&key)?,
            })
        })
        .unwrap();

    let error = match SimulationState::new(graph) {
        Ok(_) => panic!("live foreign sources were accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, StepError::InvalidConfig(ref reason) if reason.contains("foreign input")),
        "unexpected error: {error:?}"
    );
}
