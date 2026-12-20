#include <cstdint>
#include <utility>

#include "callback_cxx/tests/iox2_probe_test.hpp"
#include "callback_cxx_tests/iox2_span_probe_gen/iox2_span_probe_cxx_bridge.h"

namespace cfw::callback_cxx_tests {

void Iox2SpanProbeCallback::run(Iox2SpanProbeCxxInputs& inputs, Iox2SpanProbeCxxOutputs& outputs,
                                const Context& /*context*/) {
    const std::uint64_t span_len = inputs.span_len();
    const std::uint64_t span_value = inputs.span_has_value() ? inputs.span_value() : 0;
    const std::uint64_t span_at0 = span_len > 0 ? inputs.span_at(0) : 0;
    const std::uint64_t span_at1 = span_len > 1 ? inputs.span_at(1) : 0;
    if (span_len > 0) {
        (void)inputs.span_header();
    }
    const bool span_popped = inputs.span_pop();
    inputs.span_clear();

    const std::uint64_t req_len = inputs.required_len();
    const std::uint64_t req_value = inputs.required_has_value() ? inputs.required_value() : 0;
    const std::uint64_t req_at0 = req_len > 0 ? inputs.required_at(0) : 0;
    const std::uint64_t req_at1 = req_len > 1 ? inputs.required_at(1) : 0;
    if (req_len > 0) {
        (void)inputs.required_header();
    }
    const bool req_popped = inputs.required_pop();
    inputs.required_clear();

    std::uint64_t report = span_len;
    report = report * 100 + req_len;
    report = report * 100 + span_value;
    report = report * 100 + span_at0;
    report = report * 100 + span_at1;
    report = report * 100 + req_value;
    report = report * 100 + req_at0;
    report = report * 100 + req_at1;
    report = report * 4 + static_cast<std::uint64_t>(span_popped) + 2 * static_cast<std::uint64_t>(req_popped);
    auto output_span = outputs.output_span();
    auto second = output_span.take_entry_uninit();
    if (second) {
        auto second_output = std::move(*second).init<std::uint64_t>(report + 1);
        std::move(second_output).send();
    }
    auto first = output_span.take_entry(report);
    if (first) {
        std::move(*first).send();
    }
}

std::unique_ptr<Iox2SpanProbeCallback> make_iox2_span_probe_callback() {
    return std::make_unique<Iox2SpanProbeCallback>();
}

}  // namespace cfw::callback_cxx_tests
