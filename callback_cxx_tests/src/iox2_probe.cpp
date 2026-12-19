#include "callback_cxx_tests/iox2_probe_gen/iox2_probe_cxx_bridge.h"

#include <cstdint>

#include "callback_cxx_tests/src/iox2_probe.hpp"

namespace cfw::callback_cxx_tests {

void Iox2ProbeCallback::run(Iox2ProbeCxxInputs& inputs,
                            Iox2ProbeCxxOutputs& outputs,
                            const Context& /*context*/) {
    const bool has_input = inputs.input_has_value();
    const std::uint64_t value = has_input ? inputs.input_value() : 0;
    const std::size_t input_len = inputs.input_len();
    const std::uint64_t first = input_len > 0 ? inputs.input_at(0) : 0;
    const bool pointer_present = inputs.input_try_value() != nullptr;
    if (has_input) {
        (void)inputs.input_header();
    }
    const bool popped = inputs.input_pop();
    inputs.input_clear();

    const std::size_t event_len = inputs.events_len();
    const std::uint64_t event_count = inputs.events_count();
    const std::uint64_t event_id =
        event_len > 0 ? inputs.events_event_id(0) : 0;
    const std::uint64_t record_count =
        event_len > 0 ? inputs.events_record_count(0) : 0;

    std::uint64_t report = value * 100000000ULL;
    report += first * 1000000ULL;
    report += event_id * 10000ULL;
    report += event_count * 100ULL;
    report += record_count * 10ULL;
    report += static_cast<std::uint64_t>(input_len);
    if (has_input) {
        report += 1ULL << 40;
    }
    if (pointer_present) {
        report += 1ULL << 41;
    }
    if (popped) {
        report += 1ULL << 42;
    }
    outputs.output_value() = report;
    outputs.output_send();
    outputs.notify_send();
}

std::unique_ptr<Iox2ProbeCallback> make_iox2_probe_callback() {
    return std::make_unique<Iox2ProbeCallback>();
}

} // namespace cfw::callback_cxx_tests
