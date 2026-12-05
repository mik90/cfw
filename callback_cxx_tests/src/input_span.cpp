#include "callback_cxx_tests/input_span_probe_gen/input_span_probe_cxx_bridge.rs.h"

#include <cstdint>
#include <string>
#include <utility>

#include "callback_cxx_tests/src/input_span.hpp"

namespace cfw::callback_cxx_tests {

void InputSpanProbeCallback::run(InputSpanProbeCxxInputs& inputs,
                             InputSpanProbeCxxOutputs& outputs,
                             const Context& /*context*/) {
    std::string report = std::to_string(inputs.value_len());
    if (inputs.value_len() > 0) {
        report.push_back(':');
        report += std::to_string(inputs.value_at(0));
    }

    report.push_back(':');
    report += inputs.value_pop() ? "1" : "0";

    report.push_back(':');
    report += std::to_string(inputs.value_len());
    if (inputs.value_len() > 0) {
        report.push_back(':');
        report += std::to_string(inputs.value_at(0));
    }

    inputs.value_clear();
    report.push_back(':');
    report += std::to_string(inputs.value_len());
    report.push_back(':');
    report += inputs.value_pop() ? "1" : "0";

    outputs.report_value() = std::move(report);
    outputs.report_send();
}

std::unique_ptr<InputSpanProbeCallback> make_input_span_probe_callback() {
    return std::make_unique<InputSpanProbeCallback>();
}

} // namespace cfw::callback_cxx_tests
