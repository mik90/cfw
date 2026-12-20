#pragma once

#include <memory>

namespace cfw {
// Defined by the cxx-generated header for callback_cxx.
struct Context;
}  // namespace cfw

namespace cfw::callback_cxx_tests {

// Defined by the cxx-generated header for this test package; forward declared here so
// this header can be included from that generated header.
struct Iox2ProbeCxxInputs;
struct Iox2ProbeCxxOutputs;
struct Iox2ObserverCxxInputs;
struct Iox2ObserverCxxOutputs;
struct Iox2RepeatedProbeCxxInputs;
struct Iox2RepeatedProbeCxxOutputs;
struct Iox2RequiredProbeCxxInputs;
struct Iox2RequiredProbeCxxOutputs;
struct Iox2SpanProbeCxxInputs;
struct Iox2SpanProbeCxxOutputs;

class Iox2ProbeCallback {
  public:
    void run(Iox2ProbeCxxInputs& inputs, Iox2ProbeCxxOutputs& outputs, const Context& context);
};

std::unique_ptr<Iox2ProbeCallback> make_iox2_probe_callback();

class Iox2ObserverCallback {
  public:
    void run(Iox2ObserverCxxInputs& inputs, Iox2ObserverCxxOutputs& outputs, const Context& context);
};

std::unique_ptr<Iox2ObserverCallback> make_iox2_observer_callback();

class Iox2RepeatedProbeCallback {
  public:
    void run(Iox2RepeatedProbeCxxInputs& inputs, Iox2RepeatedProbeCxxOutputs& outputs, const Context& context);
};

std::unique_ptr<Iox2RepeatedProbeCallback> make_iox2_repeated_probe_callback();

class Iox2RequiredProbeCallback {
  public:
    void run(Iox2RequiredProbeCxxInputs& inputs, Iox2RequiredProbeCxxOutputs& outputs, const Context& context);
};

std::unique_ptr<Iox2RequiredProbeCallback> make_iox2_required_probe_callback();

class Iox2SpanProbeCallback {
  public:
    void run(Iox2SpanProbeCxxInputs& inputs, Iox2SpanProbeCxxOutputs& outputs, const Context& context);
};

std::unique_ptr<Iox2SpanProbeCallback> make_iox2_span_probe_callback();

}  // namespace cfw::callback_cxx_tests
