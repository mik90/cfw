#include "callback_cxx_tests/iox2_repeated_probe_gen/iox2_repeated_probe_cxx_bridge.h"

#include <cstdint>

#include "callback_cxx_tests/src/iox2_probe.hpp"

namespace cfw::callback_cxx_tests {

void Iox2RepeatedProbeCallback::run(Iox2RepeatedProbeCxxInputs& raw_inputs,
                                    Iox2RepeatedProbeCxxOutputs& raw_outputs,
                                    const Context& /*context*/) {
    Iox2RepeatedProbeInputsInputView inputs(raw_inputs);
    Iox2RepeatedProbeResultsOutputView results(raw_outputs);

    std::uint64_t sum = 0;
    for (auto slot : inputs) {
        if (slot.has_value()) {
            sum += slot.value();
            slot.pop();
        }
    }
    for (auto slot : results) {
        slot.value() = sum + slot.index();
        slot.send();
    }
}

std::unique_ptr<Iox2RepeatedProbeCallback>
make_iox2_repeated_probe_callback() {
    return std::make_unique<Iox2RepeatedProbeCallback>();
}

} // namespace cfw::callback_cxx_tests
