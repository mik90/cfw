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
struct RequiredSpanProbeCxxInputs;
struct RequiredSpanProbeCxxOutputs;

/// Observes a required span view and reports the prepared batch length and values.
class RequiredSpanProbeCallback {
  public:
    void run(RequiredSpanProbeCxxInputs& inputs, RequiredSpanProbeCxxOutputs& outputs,
             const Context& context);
};

std::unique_ptr<RequiredSpanProbeCallback> make_required_span_probe_callback();

} // namespace cfw::callback_cxx_tests
