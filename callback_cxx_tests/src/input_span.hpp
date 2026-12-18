#pragma once

#include <cstdint>
#include <memory>

namespace cfw {
// Defined by the cxx-generated header for callback_cxx.
struct Context;
} // namespace cfw

namespace cfw::callback_cxx_tests {

// Defined by the cxx-generated header for src/lib.rs; forward declared here so
// this header can be included from that generated header.
struct InputSpanProbeCxxInputs;
struct InputSpanProbeCxxOutputs;
struct StopProbeCxxInputs;
struct StopProbeCxxOutputs;

/// Observes the input-span view: capacity, front inspection, single pop,
/// shifting, clear-all, and pop-on-empty.
class InputSpanProbeCallback {
  public:
    void run(InputSpanProbeCxxInputs& inputs, InputSpanProbeCxxOutputs& outputs,
             const Context& context);
};

std::unique_ptr<InputSpanProbeCallback> make_input_span_probe_callback();

/// Requests executor shutdown through the callback context.
class StopProbeCallback {
  public:
    void run(StopProbeCxxInputs& inputs, StopProbeCxxOutputs& outputs,
             const Context& context);
};

std::unique_ptr<StopProbeCallback> make_stop_probe_callback();

} // namespace cfw::callback_cxx_tests
