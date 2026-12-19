#include "callback_cxx_tests/repeated_probe_gen/repeated_probe_cxx_bridge.h"

#include <string>

#include "callback_cxx_tests/src/repeated_probe.hpp"

namespace cfw::callback_cxx_tests {

void RepeatedProbeCallback::run(RepeatedProbeCxxInputs& raw_inputs,
                                 RepeatedProbeCxxOutputs& raw_outputs,
                                 const Context& /*context*/) {
    RepeatedProbeRequiredInputView required(raw_inputs);
    RepeatedProbeOptionalInputView optional(raw_inputs);
    RepeatedProbeResultsOutputView results(raw_outputs);

    std::string report;
    for (auto slot : required) {
        const auto header = slot.header();
        (void)header;
        report += std::to_string(slot.index()) + "=" +
                  std::to_string(slot.value()) + ";";
    }
    report += "|";
    for (auto slot : optional) {
        report += std::to_string(slot.index()) + "=";
        if (slot.has_value()) {
            report += std::to_string(slot.value());
            report.push_back(':');
            report += std::to_string(slot.len());
            report.push_back(':');
            report += std::to_string(slot.at(0));
            report.push_back(':');
            report += slot.try_value() != nullptr ? "p" : "x";
            report.push_back(':');
            (void)slot.header();
            report += slot.pop() ? "p" : "x";
            slot.clear();
        } else {
            report += "none";
        }
        report += ";";
    }
    for (auto slot : results) {
        slot.value() = report + std::to_string(slot.index());
        slot.send();
    }
}

std::unique_ptr<RepeatedProbeCallback> make_repeated_probe_callback() {
    return std::make_unique<RepeatedProbeCallback>();
}

} // namespace cfw::callback_cxx_tests
