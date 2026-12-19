#include "callback_cxx_tests/input_span_probe_gen/input_span_probe_cxx_bridge.h"

#include <cstdint>
#include <limits>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

#include "callback_cxx_tests/src/input_span.hpp"

namespace cfw::callback_cxx_tests {

void InputSpanProbeCallback::run(InputSpanProbeCxxInputs& inputs,
                             InputSpanProbeCxxOutputs& outputs,
                             const Context& context) {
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

    const std::optional<std::uint32_t> callback_id =
        context.callback_names.id("probe");
    const std::optional<std::uint32_t> channel_id =
        context.channel_names.id("input_span_in");
    const std::string callback_name =
        callback_id ? std::string(context.callback_names.name(*callback_id).value_or(""))
                    : "missing";
    const std::string channel_name =
        channel_id ? std::string(context.channel_names.name(*channel_id).value_or(""))
                   : "missing";

    report.push_back(':');
    report += callback_name;
    report.push_back(':');
    report += channel_name;
    report.push_back(':');
    report += context.callback_names.id("missing").has_value() ? "1" : "0";
    report.push_back(':');
    report += context.channel_names
                      .name(std::numeric_limits<std::uint32_t>::max())
                      .has_value()
                  ? "1"
                  : "0";
    report.push_back(':');
    report.append(context.callback_name().data(), context.callback_name().size());

    outputs.report_value() = std::move(report);
    outputs.report_send();
}

std::unique_ptr<InputSpanProbeCallback> make_input_span_probe_callback() {
    return std::make_unique<InputSpanProbeCallback>();
}

void StopProbeCallback::run(StopProbeCxxInputs& /*inputs*/,
                             StopProbeCxxOutputs& /*outputs*/,
                             const Context& context) {
    context.request_stop();
}

std::unique_ptr<StopProbeCallback> make_stop_probe_callback() {
    return std::make_unique<StopProbeCallback>();
}

} // namespace cfw::callback_cxx_tests
