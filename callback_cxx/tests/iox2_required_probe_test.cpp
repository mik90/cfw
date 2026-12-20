#include "callback_cxx/tests/iox2_probe_test.hpp"

#include <cstdint>

#include "callback_cxx_tests/iox2_required_probe_gen/iox2_required_probe_cxx_bridge.h"

namespace cfw::callback_cxx_tests {

void Iox2RequiredProbeCallback::run(Iox2RequiredProbeCxxInputs& inputs,
                                    Iox2RequiredProbeCxxOutputs& outputs,
                                    const Context& /*context*/) {
    const std::uint64_t required = inputs.required();
    (void)inputs.required_header();
    const std::uint64_t events = inputs.events_count();
    outputs.output_value() = required * 10 + events;
    outputs.output_send();
}

std::unique_ptr<Iox2RequiredProbeCallback> make_iox2_required_probe_callback() {
    return std::make_unique<Iox2RequiredProbeCallback>();
}

}  // namespace cfw::callback_cxx_tests
