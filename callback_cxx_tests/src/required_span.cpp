#include "callback_cxx_tests/required_span_probe_gen/required_span_probe_cxx_bridge.h"

#include <cstdint>
#include <string>
#include <utility>

#include "callback_cxx_tests/src/required_span.hpp"

namespace cfw::callback_cxx_tests {

void RequiredSpanProbeCallback::run(RequiredSpanProbeCxxInputs& inputs,
                                    RequiredSpanProbeCxxOutputs& outputs,
                                    const Context& /*context*/) {
    std::string report = std::to_string(inputs.value_len());
    for (std::size_t index = 0; index < inputs.value_len(); ++index) {
        report.push_back(':');
        report += std::to_string(inputs.value_at(index));
    }
    inputs.value_clear();
    outputs.report_value() = std::move(report);
    outputs.report_send();
}

std::unique_ptr<RequiredSpanProbeCallback> make_required_span_probe_callback() {
    return std::make_unique<RequiredSpanProbeCallback>();
}

} // namespace cfw::callback_cxx_tests
