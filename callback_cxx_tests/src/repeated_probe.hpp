#pragma once

#include <memory>

namespace cfw {
// Defined by the cxx-generated header for callback_cxx.
struct Context;
} // namespace cfw

namespace cfw::callback_cxx_tests {

// Defined by the cxx-generated header for src/lib.rs; forward declared here so
// this header can be included from that generated header.
struct RepeatedProbeCxxInputs;
struct RepeatedProbeCxxOutputs;

/// Exercises repeated input/output proxy views.
class RepeatedProbeCallback {
  public:
    void run(RepeatedProbeCxxInputs& inputs, RepeatedProbeCxxOutputs& outputs,
             const Context& context);
};

std::unique_ptr<RepeatedProbeCallback> make_repeated_probe_callback();

} // namespace cfw::callback_cxx_tests
